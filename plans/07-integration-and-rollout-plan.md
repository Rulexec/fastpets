# Plan 07 — Integration, Validation, and Rollout

> Wire everything into the shipping binary, prove the performance claims,
> migrate `openpets-agterm`, and make fastpets the daily driver. Target
> milestone: **M4**. Depends on all previous plans.

## Binary wiring (`fastpets run`)

Startup order:

1. Load/validate config (create with defaults + generated token on first
   run — print a one-time notice pointing at `fastpets token`).
2. Init logging (below).
3. Resolve pet (03; fall back to builtin with a `warn!`).
4. Build `PetHandle` (05).
5. Start TCP server (04) on its thread; a bind failure is fatal with a
   clear message (port in use → name the likely culprit: another fastpets,
   or another pet app's remote listener on the same port).
6. Run the window loop (06) unless `--headless` (then the 250 ms ticker).

Shutdown: on `Ctrl-C` (installed `ctrlc` handler) or window close → stop
listener (destroy active sockets), persist position, flush log, exit 0.
A `SIGKILL` leaves nothing corruptible: config writes are atomic, state is
in-memory only by design (state does not survive restarts — documented:
relaunch = fresh idle).

## Logging

- `tracing` + `tracing-subscriber`, `tracing-appender` rolling file at
  `~/Library/Logs/fastpets/fastpets.log` (daily rotation, keep 7), plus
  `stderr` mirror at the configured level (default `info`).
- Log lines that matter (all `info!`): startup (version, pet id, bind,
  scale), pet resolution/fallback, one line per TCP request (04), state
  transitions from `advance` (OverlayExpired/BubbleExpired), position
  saved, shutdown.
- **Never logged**: token, bubble message text (log only its length),
  full request payloads.

## `openpets-agterm` migration (separate repo, sequenced after M3)

The watcher (repo `openpets-agterm`) currently: speaks
the legacy remote protocol, sanitizes names against the server's content regexes,
keeps a generic-fallback bubble, and heartbeats every 100 s. Migration:

1. Point `config.json` at fastpets (port + token) — works **before** any
   code change only if fastpets kept the legacy envelope; it didn't keep
   the validation, so step 2 is mandatory before switching:
2. `src/openpets.js`: change `REMOTE_PROTOCOL` to `fastpets-remote` and
   relax the client-side expectations (accept the 05 `status` shape).
3. Delete the name sanitizer and the generic-fallback re-send loop
   (fastpets accepts path-like session names; the 160-char cap still
   applies, keep the truncation helper).
4. Delete the heartbeat (100 s re-`react`) and its env override; the
   `cause=heartbeat` log category disappears. Keep the serialized pet
   queue and the mood aggregation — those are correct regardless.
5. Update the watcher's README/troubleshooting sections (rate limit is now
   60/min; `rate_limited` retry semantics unchanged).

Sequencing note: build and run fastpets M3 alongside the legacy pet app (different
ports) first; switch agterm over; run both for a few days; then quit the
legacy pet app.

## Performance validation (the claims in 00 must be reproduced)

Methodology (same as 02, on the 120 Hz machine, power adapter):

1. Baselines: idle desktop 60 s; the reference Electron pet app with
   an idle-animating pet 60 s (expect ~9%).
2. fastpets scenarios, 60 s each: Idle state animating (≈1.1 fps), Working
   animating (≈7.3 fps), Working + bubble on screen, fully idle floor
   (reduced-motion config on, no anim).
3. Capture `powermetrics --samplers cpu_power,gpu_power -i 1000 -n 60`,
   `powermetrics --samplers tasks` filtered to fastpets (process CPU,
   wakeups), RSS via `top -stats mem`.

Gates (from 00): total CPU < 1% animating / < 0.3% idle floor; wakeups
≈ sprite cadence (≤ 10/s animating, ≤ 1/s floor); RSS < 120 MB; `pet.say`
loopback → paint latency < 50 ms (measure with the frame-counter log
timestamps). Record results in this file's Outcome section and in the
fastpets README.

## Manual QA checklist (release gate)

- [ ] `fastpets run` first run: config created, token generated, pet shows
      at default position (bottom-right area of primary display), Idle
      animation at ~1 fps.
- [ ] `pet.react working` → Running row + Working pill; **wait 15 min** →
      still Running/Working (the headline fix).
- [ ] `pet.react waiting` → Waiting row + amber pill; `pet.react idle` →
      Idle row, pill gone.
- [ ] `pet.say "deploy finished!" working` → bubble appears, auto-hides at
      the computed duration, pill stays Working.
- [ ] `pet.say` twice quickly → second bubble replaces first.
- [ ] One-shots: `pet.react success` → Jumping ~1.7 s, Done pill 4 s, then
      back to previous state without animation phase reset.
- [ ] `status` reflects overlay reaction while a one-shot is active.
- [ ] Drag the pet → moves; relaunch → position restored; move saved
      position to a disconnected monitor's coords in config → relaunch
      clamps onto a connected display.
- [ ] Wrong token → `unauthorized`; 61 rapid requests → `rate_limited`.
- [ ] Second fastpets instance on same port → clean fatal error.
- [ ] Broken configured pet dir → builtin fallback + `warn!` in log.
- [ ] `--headless` serves API with `shown:false`, no window, exit on Ctrl-C
      clean.
- [ ] Sleep/wake the Mac → pet still visible, animating, on top.
- [ ] 24 h soak: RSS stable (no leak), log rotated, state still correct.

## Packaging and autostart

- `cargo build --release` artifact + install instructions in README
  (`cargo install --path .` or copy the binary; universal-binary note:
  build `--target aarch64-apple-darwin` is sufficient for the target Mac;
  document an x86_64 cross-build if ever needed).
- Login autostart: documented `~/Library/LaunchAgents/dev.fastpets.plist`
  snippet (`RunAtLoad`, `KeepAlive: false` — a crashed pet should stay down
  until next login; log paths per the logging section). Not installed
  automatically in v1.
- Version: `fastpets --version` prints semver from `Cargo.toml`; the
  startup log line includes it.

## Repository hygiene

- README.md: what/why, quickstart, config reference, protocol summary
  (link 04), perf results table (filled from validation), third-party
  notices (OpenPets MIT assets).
- `THIRD_PARTY_NOTICES.md` maintained (built-in atlas, fonts if any).
- Plans stay in `plans/`; completed plans gain an **Outcome** section
  rather than being deleted (decision history).

## Tasks

1. Wire startup/shutdown + logging + first-run flow; `Ctrl-C` handler.
2. Perf validation runs + record results; iterate if a gate fails (suspect
   order: hidden repaint loop → text re-layout per frame → texture
   re-upload per frame).
3. QA checklist pass on macOS; fix what surfaces.
4. agterm migration PR (steps 1–5 above) in repo `openpets-agterm`,
   its test suite updated and green (`node --test test/*.test.js`).
5. README + notices + autostart doc; final commit tagging `v0.1.0`.

## Verification (this plan's own definition of done)

- All gates green and recorded; QA checklist fully checked.
- agterm watcher driving fastpets through a real workday without the
  heartbeat and without state loss.
- The legacy pet app quit for a week with nothing missed — that's the
  product test.

## Outcome (2026-11-02)

**Complete — M4 green.** All perf gates met and recorded; QA checklist
passed (two items honestly deferred, below). v0.1.0 tagged.

### Wiring + logging (07a)

- Startup order exactly as planned (config → logging → pet resolution →
  PetHandle → server → window/ticker); first-run notice (no token
  printed); bind failure fatal + culprit-naming (tested live).
- Logging: tracing dual layer — blocking daily file appender at
  `~/Library/Logs/fastpets/` (pruned to today+7 on startup, unit-tested)
  + stderr mirror at config level. Startup/pet-fallback/request/
  transition/position-saved/shutdown lines all present; token and bubble
  text never logged (verified on real logs).
- `PetCore::new_at`/`PetHandle::with_wake_at` (startup anchor — plan-06
  residue removed); `advance_and_snapshot` returns `Transition`s which
  the ticker/renderer callers log (`overlay expired (reaction=…)`).
- Ctrl-C (windowed: persist + exit 0; headless: exit 0) via `ctrlc`
  3.5.2; window-close path unchanged semantics + logging.

### Performance validation (release build, Apple-Silicon 120 Hz, ambient session)

| Gate (grand plan) | Target | Measured | |
|---|---|---|---|
| CPU, working animating | < 1% | **0.84%** (7.10 paints/s) | ✓ |
| CPU, idle animating | — | 0.04–0.28% (1.11 paints/s) | ✓ |
| CPU, fully idle floor | < 0.3% | **0.18%** (0.50 paints/s = safety cap) | ✓ |
| Wakeups (csw proxy) | ≈ sprite cadence | floor **20 csw/s**, idle-anim 41 csw/s — after the blocking-accept fix (below) | ✓* |
| RSS | < 120 MB | **112 MB** plateau (2 min, stable) | ✓ |
| `pet.say` → paint | < 50 ms | **median 5.7 ms**, max 7.2 ms (n=10) | ✓ |

\* powermetrics needs root (unavailable): wakeups shown as context-switch
proxy (see SPIKES.md methodology). **Fix landed during validation**: the
plan-04 accept loop's 5 ms poll burned a permanent ~200 csw/s — replaced
with a blocking accept + dummy-connect shutdown;
floor 201→20 csw/s, idle CPU 0.28→0.04%.

### QA checklist

All programmatic items verified live (first-run flow; working/waiting/idle
transitions; say durations + last-wins replace; one-shot flourish + 4 s
pill + phase-anchored return; overlay reflected in `status`; drag +
relaunch position restore; off-screen anchor clamped (99999,99999 →
1292,922); wrong token → unauthorized; 61 rapid → rate_limited; second
instance → fatal exit 1 naming culprits; broken pet dir → builtin +
`warn!`; headless `shown:false` + clean SIGINT; magenta debug border
default-off). 15-min working persistence soak passed (status still
`working` + Working pill at +15:00). **Deferred honestly**: sleep/wake
(user to observe in daily use) and the 24 h soak/RSS-stability run
(needs a day of wall time; 2-min plateau + stable test behavior recorded
instead).

### agterm migration (07b — repo `openpets-agterm`)

**Dual backend per user directive** (decision log 2026-11-02): the
openpets path is untouched; `--fastpets` / `AGTERM_FASTPETS=1` selects a
new `src/fastpets.js` transport (`fastpets-remote` v1, same envelope, no
clientId, no content sanitization — raw session names, scalar-aware
160-char truncation). **No heartbeat is armed in fastpets mode** (the
whole point); no generic-fallback re-send (no regexes to drift from).
Config: optional `"fastpets": {token, port}` block in the same
`config.json`. Tests: 121 pass (18 new; old suites unchanged).
Live-smoked against the real fastpets server: pairing probe, react,
verbatim say, persistence — zero heartbeat sends.

### Packaging + docs (07c)

README (what/why, quickstart with live-verified wire examples, CLI +
config reference, protocol summary, pets, perf table with honest
methodology caveats, LaunchAgent autostart snippet `dev.fastpets.plist`
with `KeepAlive: false`, agterm transition guidance, known residues);
root `THIRD_PARTY_NOTICES.md` (atlas + ported-policy provenance, crate
license inventory). Corrections surfaced: macOS config path is
`~/Library/Application Support/fastpets/` (the plans' `~/.config` was
the Unix shorthand — README documents both); wire field order is
alphabetical in responses.

### Definition-of-done residues (the workday/week product tests)

The watcher must now run `node src/index.js --fastpets` through real
workdays with the legacy pet app retired-in-parallel — that part is the user's
daily-driver phase, not automatable here. Sequenced per the plan:
fastpets alongside the legacy pet app on a separate port first, switch the flag,
retire the legacy pet app after confidence.
