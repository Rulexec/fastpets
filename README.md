# fastpets

fastpets is a native macOS desktop pet — a Rust rewrite of the slice of
[OpenPets](https://github.com/OpenPetsHQ/openpets) we actually use: a sprite
window driven over a TCP API (`pet.react` / `pet.say` / `status`), animated
OpenPets-format spritesheets, a current-state status pill, and finished /
blocked task popups.

**The headline fix: pet state never expires.** OpenPets reactions decay —
transient displays after 4 s, the busy-status badge after 120 s
(`busyStatusBadgeMs = 120_000`) — which is why a watcher
must heartbeat a re-`react` every 100 s, and why a pet
silently falls back to idle the moment the heartbeat dies. In fastpets a
reaction holds **until a client changes it**. No heartbeat, no retrigger.
Bubbles still auto-hide — that is their job; state never does.

The second reason is cost. The Electron pet window burns real CPU/GPU even
after OpenPets' perf-fixes pass: measured ~9.1% total CPU @ 120 Hz for an
idle-animating pet (~51% before the fixes). A native app presenting a
192×208 sprite quad at sprite cadence (~1–8 fps) measures **0.84% CPU**
while working, **0.04% CPU** idle-animating (see
[Performance](#performance) below).

Scope is deliberately small: one binary, one process, TCP only, macOS
first (winit keeps a Linux port possible). No plugins, wardrobe, roaming,
gaze, chat, or multi-pet management — the full non-goals list lives in the
[grand plan](plans/00-grand-plan.md), which also records the architecture
and the complete decision log.

## Quickstart

Prerequisite: Rust via [rustup](https://rustup.rs/) (MSRV 1.93), macOS.

```sh
cargo build --release
./target/release/fastpets            # windowed pet + TCP API
# or install into ~/.cargo/bin:
cargo install --path . && fastpets
```

**First run**: fastpets creates `config.toml` with defaults and a freshly
generated API token, and prints a one-time notice pointing at
`fastpets token`. The pet (bundled Hoodie Cat) appears near the
bottom-right of the primary display, animating idle at ~1 fps. Drag it
by the sprite itself (or its pill/bubble) — clicks on the transparent
area around the pet fall through to the windows below; the position is
remembered. Set `[window] click_through = false` to restore
drag-anywhere-in-the-rect behavior.

**Menu bar**: a paw icon (🐾 fallback) in the macOS menu bar carries
**Hide Pet / Show Pet** — hiding parks the window and the entire frame
loop (the TCP API stays up; `shown:false` comes back while hidden, state
keeps advancing, and the pet re-appears in its current state) —
**Caffeinate While Working**, a checkbox that keeps the Mac awake while
work is in progress (see below), **Open logs**, which shows the window
with the logs other services sent over the API (see
[Service logs](#service-logs-logsappend) below), and **Quit fastpets**,
the GUI quit path (the pet window has no close button). Every launch
starts visible.

Get the token, then drive the pet over TCP — one line in, one line out:

```sh
fastpets token
# → prints the 43-char token from config.toml

# What is the pet doing?
printf '%s\n' '{"id":"q1","protocol":"fastpets-remote","version":1,"token":"<TOKEN>","method":"status"}' | nc 127.0.0.1 18421

# Start working: sprite switches to the working row, "Working" pill appears
# — and STAYS until you say otherwise (no heartbeat needed):
printf '%s\n' '{"id":"q2","protocol":"fastpets-remote","version":1,"token":"<TOKEN>","method":"pet.react","params":{"reaction":"working"}}' | nc 127.0.0.1 18421

# Pop a finished-task bubble (auto-hides; pill stays Working):
printf '%s\n' '{"id":"q3","protocol":"fastpets-remote","version":1,"token":"<TOKEN>","method":"pet.say","params":{"message":"deploy finished!","reaction":"success"}}' | nc 127.0.0.1 18421
```

Each command prints one JSON response line, e.g.
`{"id":"q2","ok":true,"result":{"reaction":"working","shown":true}}`
(field order on the wire is alphabetical), then the server closes the
connection. Replace `<TOKEN>` with the output of `fastpets token`.
Reactions: `idle thinking working editing running
testing waiting waving success error celebrating` (the OpenPets 11).

`fastpets run --headless` serves the same API without a window (results
report `shown:false`; state is still applied).

## CLI reference

```
fastpets [OPTIONS] [COMMAND]        # default command: run
```

| Command | Flags | Meaning |
|---|---|---|
| `run` | `--headless` | TCP server + state machine + ticker, no window |
| | `--pet <ID>` | Pet id override for this run only |
| | `--port <N>` | Port override for this run only |
| | `--bind <ADDR>` | Bind address override (loopback/private IPv4 only) |
| | `--scale <F>` | Sprite scale override: 0.35 \| 0.5 \| 0.75 \| 1.0 \| 1.25 |
| `token` | `--generate` | Print the configured token; `--generate` writes a new one |
| `pets` | | List discovered pet ids and their source (own/openpets/builtin) |
| (global) | `--config <PATH>` | Config file path (default: see below) |
| | `--version`, `-V` | `fastpets 0.1.1` (semver from Cargo.toml) |
| | `--help`, `-h` | Usage |

Exit codes: **0** success (incl. Ctrl-C shutdown of `run`); **1** startup
or runtime error (invalid config, bad `--scale`/`--bind`, missing token,
port already in use); **2** CLI usage error.

## Config reference

Default path: `<config dir>/fastpets/config.toml` — on macOS
`~/Library/Application Support/fastpets/config.toml`, on Linux
`~/.config/fastpets/config.toml`. Missing file → created with defaults and
a generated token. Hand-edit freely: saves are atomic (write `.tmp`, then
rename), and unknown keys only warn (forward compatibility).

```toml
# Written by fastpets on first run; safe to hand-edit.
bind = "127.0.0.1"          # API bind (loopback/private IPv4 literal only)
port = 18421                # API port (openpets keeps 18420 — both pets can run side by side)
token = "…"                 # 43..=256 chars of A-Za-z0-9_- (generated)

[pet]
id = "builtin"              # "builtin" = bundled Hoodie Cat
scale = 0.75                # one of 0.35 | 0.5 | 0.75 | 1.0 | 1.25
flip_x = false              # mirror the sprite horizontally
reduced_motion = false      # freeze each sprite state on its first frame
                            # (accessibility; also the perf-floor mode)

[window]
# x = 1233.5               # bottom-center anchor in logical points;
# y = 884.0                # written by the app on drag/quit; absent = default
# click_through = true     # drag by opaque pixels only; transparent regions
                           # pass clicks through (false = whole-rect drag)

[log]
level = "info"              # error | warn | info | debug

# [caffeinate]              # sleep prevention while working (off by default);
# enabled = true            # the menu checkbox writes this key. The whole
                            # section is omitted while off.

# [service_logs]            # where `logs.append` stores its files (one per
# dir = "/path/to/dir"       # service). Omitted = the platform data dir:
                            # ~/Library/Application Support/fastpets/
                            # service-logs (macOS) or ~/.local/share/
                            # fastpets/service-logs (Linux)
```

Malformed TOML or invalid values fail startup with an error naming the
file. `token`/`window` keys are omitted from the file while unset (and
`click_through` while at its `true` default, `[caffeinate]` while off,
`[service_logs]` while `dir` is not set).

## Protocol summary

Line-delimited JSON over TCP (`fastpets-remote` v1). **One request per
connection**: send one JSON line, receive exactly one response line, server
closes — with ONE deliberate exception: `events.subscribe` keeps its
connection open after the ack and pushes event lines (see
[Pet events](#pet-events-eventssubscribe)). Single shared token auth
(constant-time SHA-256 comparison). Rate limit: 60 requests per rolling
60 s per peer IP — unauthenticated attempts burn the same budget, and a
subscription burns one request for its whole life. `logs.append` has its
own bucket of 600 requests per 60 s, so a chatty service can never use
up the budget of the pet methods. Timeouts 3 s idle /
10 s absolute (the request phase only); max 16 concurrent connections;
4096-byte line cap. Full spec:
[`plans/04-tcp-api-plan.md`](plans/04-tcp-api-plan.md).

Request/response envelope:

```json
{"id":"q2","protocol":"fastpets-remote","version":1,"token":"…","method":"pet.react","params":{"reaction":"working"}}
{"id":"q2","ok":true,"result":{"reaction":"working","shown":true}}
{"id":null,"ok":false,"error":{"code":"unauthorized","message":"Request rejected."}}
```

| Method | Params | Result |
|---|---|---|
| `status` | `{}` (or absent) | `{appRunning:true, protocolVersion:1, pet:{id, displayName, builtin}, state:{reaction, label?}, visible, sessions?}` |
| `pet.react` | `{"reaction":"working"}` | `{shown:true, reaction:"working"}` |
| `pet.say` | `{"message":"…","reaction":"…"?}` | `{shown:true}` (+`reaction` echo when supplied) |
| `sessions.report` | `{"provider":"agterm","sessions":[{"id":"s1","status":"running"},…]}` | `{shown:true, reaction:"waiting", counts:{providers, running, blocked, completed, idle}}` |
| `events.subscribe` | `{"cursor":41}` (optional; `{}` / absent = from now) | `{cursor:41}` ack line, then one bare event line per event (see below) |
| `logs.append` | `{"service":"agterm","entries":[{"level":"error","message":"boom","ts":1765015872345?},…]}` | `{stored:2}` |

`message`: 1..=160 chars after trim, ≤ 640 UTF-8 bytes, no control
characters. `sessions.report` limits: provider 1..=32 chars, 0..=64
sessions per report, session ids 1..=64 chars, unique within the report,
no control characters, and no `name` field (names stay client-side).
Session statuses: `running` | `blocked` | `completed` | `idle`.
`logs.append` limits: see [Service logs](#service-logs-logsappend).
Error
codes: `invalid_request`, `invalid_version`, `unknown_method`,
`invalid_params`, `unauthorized`, `rate_limited`, `internal`.

`shown` and `visible` reflect real visibility: while the pet is hidden
via the menu-bar toggle, reactions and says are still applied to the
state machine (`status` stays current) but report `shown:false`, and
nothing appears on screen until you show the pet again — hiding sticks
across agent activity.

### Session reports (sessions mode)

`sessions.report` sends the FULL session set of ONE provider; fastpets
stores it and derives the mood itself. A report replaces exactly its own
provider's set — several sources can stay in sync side by side, and an
empty array clears only the named provider. Once ANY report arrived,
fastpets is in **sessions mode**:

- The mood aggregates over ALL providers: any `blocked` → `waiting`;
  else any `running` → `working`; else `idle` (the pet looks exactly as
  before).
- A looping `pet.react` no longer changes the mood — fastpets answers
  with the bubble `pet.react <reaction> ignored: sessions mode is
  active` so a stale provider is visible and can be updated. `pet.say`
  keeps its own message (only its looping reaction part is ignored,
  silently); one-shot reactions (`success`, `error`, `waving`,
  `celebrating`) still play their flourish.
- The `status` result gains the additive `sessions` field with the
  provider count and the counts over all providers. The field is absent
  before the first report — that is legacy mode (`pet.react` drives the
  mood, as above). A fastpets restart is the only way back to legacy
  mode (reports are not persisted).
- Reports are facts, not heartbeats: an unchanged report never resets
  the animation phase and never clears a one-shot. A hard-crashed
  provider leaves its last report in place until it restarts and syncs
  (no TTL, no heartbeat).

### Pet events (`events.subscribe`)

A double click on the pet becomes a wire event providers can react to.
`events.subscribe` is the only streaming method: one request as usual,
one ack line at once, then the server keeps the connection open and
writes ONE bare event line per event as it happens (no envelope — the
first line is the ack, every later line is an event object):

```json
{"id":"req-1","ok":true,"result":{"cursor":41}}          ← the ack
{"seq":42,"kind":"pet.double_click","reaction":"waiting",
 "sessions":{"providers":1,"running":1,"blocked":1,"completed":0,"idle":0}}   ← an event
```

- **Client obligations**: do NOT half-close the write side after
  subscribing (it reads as EOF on the server's liveness check and ends
  the stream); do not send anything else on the connection.
- **Event object**: `seq` grows by one per event within one fastpets
  run; `kind` is a closed set (`pet.double_click` today — a client that
  does not know a kind skips that event); `reaction` is the mood at
  click time; `sessions` is the counts object over all providers,
  absent in legacy mode.
- **Cursor and replay**: the first subscribe sends no cursor and starts
  from now. A reconnect passes the last seen seq as `cursor` and first
  receives every missed event, then continues live. The log keeps the
  newest 64 events; older ones are dropped and their seqs stay unused.
  After a fastpets restart the seq restarts — the ack's cursor moved
  back, the client resyncs to it. Events that happened while no server
  ran are lost by design.
- **Liveness is silent**: the server wakes every 30 s and peeks the
  read side — a closed peer ends the stream (the connection permit
  frees), a live peer costs nothing. Nothing crosses the wire.
- **Provider guide (`pet.double_click`)**: fastpets takes NO action on
  the click — the mood, the bubble, and the state never change. Each
  provider decides what the event means using its own data plus the
  event context. Keep at most ONE stream per provider: every
  authenticated subscriber receives every event, and a stream parks one
  of the 16 connection permits for its whole life. Every
  `pet.double_click` means: two left presses within 500 ms over
  grabbable ink (sprite pixels or the pill/bubble), no drag between.
  Nothing fires while the pet is hidden (an invisible window receives
  no clicks). For example, a terminal watcher can subscribe and focus the
  work the pet shows: the newest blocked session (selecting it
  also makes it active), else the running session, else it just raises
  the window.

### Caffeinate While Working

The menu-checkbox (config `[caffeinate] enabled`, default off) keeps one
`caffeinate -ids` child process alive while work is in progress, so the
Mac does not sleep:

- **On when at least one session has status `running`** — a blocked
  session does not stop it while another session still runs. Before any
  session report arrived (legacy mode), a work-like persistent reaction
  (`working`, `running`, `editing`, `testing`, `thinking`) drives it
  instead.
- One process maximum, owned by fastpets — not one per session. A 60 s
  grace period runs before the stop after the condition ends (a short
  pause between two tasks must not restart the process; the stop lands
  within ~61 s).
- Unchecking stops the process immediately and persists the toggle;
  checking it starts the process at once when the condition holds. Quit
  (menu or window close) stops it too. Works while the pet is hidden.

Caveats: a hard-crashed provider freezes its last session set until it
restarts. The caffeinate child runs as `caffeinate -ids -w <fastpets
pid>`, so it exits by itself on any fastpets death — including a crash
or SIGKILL — and never outlives the pet.

### Service logs (`logs.append`)

Any service that talks to the API can hand fastpets its logs; fastpets
stores them and shows them in a native window, so a warning from a
companion tool is visible without opening a terminal:

```sh
printf '%s\n' '{"id":"l1","protocol":"fastpets-remote","version":1,"token":"<TOKEN>","method":"logs.append","params":{"service":"agterm","entries":[{"level":"error","message":"build failed\n    at src/main.rs:42"},{"level":"info","message":"retried"}]}}' | nc 127.0.0.1 18421
# → {"id":"l1","ok":true,"result":{"stored":2}}
```

- `service` names the log file (`<service>.log`) and the sidebar row:
  1..=64 chars of `A-Za-z0-9._-`, first char ASCII alphanumeric.
- `entries`: 1..=64 objects per request, each with exactly `level`,
  `message`, and the optional `ts`. `level` is `trace` | `debug` |
  `info` | `warn` | `error`. `message` is 1..=2048 chars; `\n` and
  `\t` are allowed (a multi-line message stays one entry), every other
  control character is rejected. `ts` is epoch milliseconds; when absent
  fastpets stamps the time of receipt. The 4096-byte line cap bounds the
  request: a client with more to send makes more requests.
- Every violation answers `invalid_params`; a successful call answers
  `{"stored":N}`. The method also works with `--headless` (files only).
- Files: one plain-text file per service, append-only, in
  `service_logs.dir` (default above). One line per entry in UTC:
  `2026-12-06T18:06:45.026Z WARN  careful` (the level is padded to five
  characters); the continuation lines of a multi-line message follow
  unindented. `tail -f` works. There is no rotation and no size cap: a
  file shrinks only when you press **Clear** in the window.
- **The window** (menu → **Open logs**): the sidebar lists every service
  alphabetically with an unread dot — white for unseen `trace`/`debug`/
  `info` logs, yellow for an unseen `warn`, red for an unseen `error`
  (the worse one wins). Selecting a service clears its dot and shows its
  newest lines (the last 256 KiB) in local time, scrolled to the end;
  the text is selectable. **Clear** deletes the service's file and its
  row. The close button only hides the window; **Open logs** brings it
  back at the same size and position.
- **On the pet**: only unseen `warn` and `error` logs reach it. The
  pet's pill gets a dot — yellow or red — inside the pill it is already
  showing (`Working`, `Oops`, …); an idle pet shows a white pill
  **You have unread logs** instead. Selecting the service in the window
  clears the dot.
- Unread state (the sidecar `_read_offsets.json`) and the files survive
  a fastpets restart: the dots come back until you read the logs.

## Pets

A pet is a folder with a `pet.json` and an OpenPets-format spritesheet
atlas (`spritesheet.webp` or static `spritesheet.svg`): 192×208 frames in
8 columns; V1 is 9-row (1536×1872), V2 is 11-row (1536×2288). The per-state
row/frame/duration table is ported verbatim from OpenPets. Atlas format
details: [`plans/03-pet-format-plan.md`](plans/03-pet-format-plan.md).

Resolution order for the configured `pet.id` (never fails — a broken pet
falls back to the builtin with a `warn!` in the log):

1. a path-like id loads from that folder directly;
2. own pets dir: `<config dir>/fastpets/pets/<id>/`
   (macOS: `~/Library/Application Support/fastpets/pets/<id>/`);
3. OpenPets installed pets:
   `~/Library/Application Support/openpets/pets/<id>/`;
4. builtin bundled Hoodie Cat (MIT-credited, see
   [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md) and
   [`crates/fastpets-pet/THIRD_PARTY_NOTICES.md`](crates/fastpets-pet/THIRD_PARTY_NOTICES.md)).

`fastpets pets` lists every discoverable pet id with its source
(`own` / `openpets` / `builtin`).

## Performance

Measured 2026-11-02, release build, Apple-Silicon 120 Hz MacBook, ambient
loaded session (live user session, power adapter). Methodology and the
render-stack spike behind these numbers: [`SPIKES.md`](SPIKES.md).

| Scenario | fastpets 0.1.1 | OpenPets (perf-fixes, re-measured same session) |
|---|---|---|
| CPU, working animating (~7.3 fps sprite) | **0.84%** | ~7.4% combined (Helper 5.05 + Renderer 1.49 + main 0.88) |
| CPU, idle animating (~1.1 fps) | **0.04–0.28%** (post accept-fix runs: 0.04%) | same family, ~7% idle-animating (grand-plan reference) |
| CPU, fully idle floor (reduced motion) | **0.18%** | ~9% (grand-plan reference) |
| Context switches/s, idle floor | **20 csw/s** (201 before the blocking-accept fix) | ~1,400 csw/s family |
| Context switches/s, idle animating | **41 csw/s** | — |
| RSS | **112 MB plateau** (2-min probe, stable) | ~300 MB+ |
| `pet.say` → first paint latency | **median 5.7 ms, max 7.2 ms** (n=10) | — |
| Paint cadence | exactly sprite cadence (1.11/s idle, 7.10/s working, 0.50/s floor = safety cap) | — |

Honest caveats: `powermetrics` requires root and was unavailable, so
wakeups are reported as a context-switch (csw) proxy rather than true
wakeups; total-system CPU% is not comparable on an ambient-loaded session,
so per-process numbers are reported. Against the grand-plan targets —
< 1% CPU animating, < 0.3% idle floor, < 120 MB RSS, < 50 ms
`pet.say`→paint latency — **all four are met**.

## Login autostart (macOS)

Not installed automatically in v1. To start fastpets at login, save this
as `~/Library/LaunchAgents/dev.fastpets.plist` (adjust the binary path to
wherever your release build lives; `cargo build --release` output is
`./target/release/fastpets`, `cargo install --path .` puts it in
`~/.cargo/bin/fastpets`):

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>dev.fastpets</string>
  <key>ProgramArguments</key>
  <array>
    <string>/Users/YOU/.cargo/bin/fastpets</string>
  </array>
  <key>RunAtLoad</key><true/>
  <!-- Deliberate: a crashed pet stays down until the next login
       (no crash-restart loop). -->
  <key>KeepAlive</key><false/>
  <key>StandardOutPath</key><string>/Users/YOU/Library/Logs/fastpets/launchd.out.log</string>
  <key>StandardErrorPath</key><string>/Users/YOU/Library/Logs/fastpets/launchd.err.log</string>
</dict>
</plist>
```

The app's own log (one line per request, state transitions, startup /
shutdown; never the token or bubble text) is written separately to
`~/Library/Logs/fastpets/fastpets.<YYYY-MM-DD>` with daily rotation and
7 days of history — the LaunchAgent paths above only catch the process's
raw stdout/stderr. Create the log dir once, then load:

```sh
mkdir -p ~/Library/Logs/fastpets
launchctl load ~/Library/LaunchAgents/dev.fastpets.plist
# undo: launchctl unload ~/Library/LaunchAgents/dev.fastpets.plist
```

Universal binary: `cargo build --release` (native `aarch64-apple-darwin`)
is sufficient for Apple-Silicon Macs — an explicit
`--target aarch64-apple-darwin` pin works too. An x86_64 cross-build
(`--target x86_64-apple-darwin` + `lipo -create` to merge) is only worth
documenting if an Intel Mac ever needs to run it.

## Status and roadmap

**v0.1.1 (initial release: v0.1.0) — milestone M4, the daily-driver slice, complete.** TCP API
(`fastpets-remote` v1), persistent state machine, winit + wgpu window
with pill / bubbles / drag + position memory, config + CLI + logging,
pet-package loading with builtin fallback, measured performance (above).
Development is plan-driven; every plan in
[`plans/`](plans/) carries an Outcome section with its verification
evidence. Non-goals (what fastpets deliberately does not implement) are
listed in the [grand plan](plans/00-grand-plan.md#non-goals-explicitly-out).

Known residues, documented rather than hidden:

- **49.7-day single-frame glitch**: a never-re-anchored looping state
  glitches one frame per 49.7 days (u32 phase wrap). A startup re-anchor
  in `fastpets-state` would remove it.
- **Monitor-inset approximation**: position clamping uses winit's monitor
  geometry with a 25 px margin; macOS menu-bar/dock insets are not
  queried, so extreme edge placements can overlap them.
- Scale changes are restart-only (no live resize in v1), and state is
  in-memory by design: relaunching fastpets starts fresh at idle, exactly
  like OpenPets (position and config persist; reaction state does not).
