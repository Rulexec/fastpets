# Plan 01 — Project Scaffold

> Workspace, crate layout, dependency set, config format, CLI surface, and
> the dev workflow. Everything downstream builds on this. Target milestone:
> **M0 — skeleton builds**.

## Goal

A `fastpets` cargo workspace where every crate compiles, `cargo test` is
green (with at least one smoke test per crate), `cargo clippy --all-targets
-- -D warnings` is clean, and the binary runs (`fastpets --help`, exit 0)
before any real functionality exists.

## Workspace layout

```
fastpets/                 # the repository root
  Cargo.toml              # [workspace] members = crates/*, resolver = "2"
  rust-toolchain.toml     # pin stable toolchain
  .gitignore              # target/, *.log
  README.md               # stub: what fastpets is (fill in 07)
  plans/                  # these plans
  .cargo/config.toml      # aliases: check-all = fmt --check + clippy + test
  crates/
    fastpets-protocol/    # pure: wire types, validation, error codes
    fastpets-pet/         # pure: pet.json, atlas decode, state table
    fastpets-state/       # pure: state machine (clock injected)
    fastpets-server/      # TCP server (depends on protocol)
    fastpets-render/      # window + drawing (stack decided in 02)
    fastpets/             # bin: CLI, config, wiring, logging
```

Rust edition 2021 (or 2024 if the pinned stable supports it — pick at
scaffold time and stay consistent).

## Crate dependency contract

- `fastpets-protocol`: `serde`, `serde_json`, `thiserror`. **No** I/O, no
  threads, no clock. Deterministic.
- `fastpets-pet`: `serde`, `serde_json`, `thiserror`, `image` (WebP decode),
  `resvg`/`usvg`/`tiny-skia` (SVG rasterize). No windowing, no network.
- `fastpets-state`: `fastpets-protocol` (Reaction), `fastpets-pet`
  (SpriteState types). Clock injected as `now_ms: u64` parameters — no
  `std::time` calls inside logic (only in the thin adapter the bin/render
  provides). Deterministic and unit-testable.
- `fastpets-server`: `fastpets-protocol`, `thiserror`, `tracing`. std threads
  only — **no tokio/async** (decision log, grand plan).
- `fastpets-render`: `fastpets-pet`, `fastpets-state`, `tracing`, plus the
  spike-chosen stack (`eframe` **or** `winit` + `wgpu` + text crate). This is
  the only crate allowed to depend on a windowing/GPU stack.
- `fastpets` (bin): `clap`, `serde`+`toml`, `dirs`, `tracing`,
  `tracing-subscriber` (+ `tracing-appender`), everything above.

Keep dependency versions pinned in the workspace `[workspace.dependencies]`
table; crates reference with `workspace = true`.

## Config file

`~/.config/fastpets/config.toml` (path via `dirs::config_dir()`; overridable
with `--config`):

```toml
# Written by fastpets on first run; safe to hand-edit.
bind = "127.0.0.1"
port = 18420            # default port at scaffold time
token = "<43-char base64url>"   # generated on first run; see 04

[pet]
id = "builtin"          # pet id, or "builtin" for the bundled Hoodie Cat
scale = 0.75            # one of 0.35 | 0.5 | 0.75 | 1.0 | 1.25
flip_x = false

[window]
# Bottom-center anchor of the sprite, logical points. Written by the app on
# move/quit; clamped to a connected display on startup.
x = 1500.0
y = 1400.0

[log]
level = "info"          # error | warn | info | debug
```

Rules:

- Missing file → create with defaults (token generated, position unset →
  place near bottom-right of the primary display's work area).
- Unknown keys → warn and ignore (forward-compat). Malformed TOML → fail
  with a message naming the file and the parse error.
- Saves are atomic: write `config.toml.tmp` then rename.
- `fastpets-state`/`fastpets-pet` never read config; the bin translates
  config into constructor arguments.

## CLI surface (clap)

```
fastpets                       # run: window + TCP server (default command)
fastpets run [--headless] [--pet <id>] [--port <n>] [--bind <addr>] [--scale <f>]
fastpets token [--generate]    # print current / generate+write a new token
fastpets pets                  # list discovered pet ids + source (own/openpets/builtin)
fastpets --version
```

- `--headless`: run the TCP server + state machine with a ticker, no window
  (used by protocol tests, smoke scripts, and servers-without-display).
- `--port/--bind/--pet/--scale` override config for this run only.
- Exit codes: 0 ok; 1 runtime error (bind failure, config invalid); 2 CLI
  usage error.

## Tasks

1. `git init`, workspace `Cargo.toml`, `rust-toolchain.toml`, `.gitignore`,
   `.cargo/config.toml` aliases (`cargo check-all` = fmt check + clippy -D
   warnings + test).
2. Create the six crates with `lib.rs`/`main.rs` doc headers stating each
   crate's responsibility (copy the crate table above) and one smoke test
   each (`assert!(true)` placeholders are acceptable *only* at M0 — replace
   in their owning plans).
3. Add `[workspace.dependencies]` with pinned versions; wire per-crate deps
   per the contract above. For `fastpets-render`, defer the stack choice:
   add **neither** eframe nor winit yet; the spike (02) does that in a
   scratch branch.
4. `fastpets` bin skeleton: clap definition with the subcommands above,
   `--help` works, `run` prints "not implemented" and exits 1.
5. Config module in the bin crate: structs + defaults + atomic save + the
   rules above, with unit tests using a tempdir (creation, round-trip,
   unknown-key tolerance, malformed TOML error).
6. `README.md` stub + `plans/` committed. Initial git commit.

## Verification

- `cargo build --workspace` succeeds.
- `cargo check-all` (fmt --check, clippy -D warnings, cargo test) green.
- `./target/debug/fastpets --help` and `fastpets pets` (empty list) exit 0.
- `cargo tree -p fastpets` shows the dependency contract holds: no windowing
  stack anywhere yet, no async runtime anywhere, protocol crate deps are
  only serde/serde_json/thiserror.

## Out of scope

- Any protocol, decode, state, or rendering logic (plans 03–07).
- CI pipelines, release automation, packaging (07).

## Outcome (2026-11-01)

**Complete — M0 green.**

- Edition **2024**, resolver 3, toolchain pinned `1.93.0`.
- Six crates + `crates/xtask` (added because cargo aliases cannot chain
  subcommands; `cargo xtask check` = fmt --check → clippy `-D warnings` →
  `cargo test --workspace`, and `.cargo/config.toml` maps
  `check-all = "xtask check"` — both plans' entry points work).
- Workspace dep versions: serde 1.0.229, serde_json 1.0.154, thiserror 2.0.21,
  image 0.25.10, resvg/usvg 0.49.0 + tiny-skia 0.12.0, tracing 0.1.44,
  tracing-subscriber 0.3.23, tracing-appender 0.2.5, clap 4.6.7, toml 1.1.8,
  dirs 7.0.0, getrandom 0.4.3, subtle 2.6.1, arc-swap 1.9.3.
- Config module: 15 unit tests (creation, round-trip, unknown-key warn,
  malformed TOML naming file + error, atomic save, scale validation).
  `window.x/y` are `Option<f32>` (unset → later default placement); scale
  serializes canonical literals (`0.75`, not f32-widened tails); missing
  fields default rather than error (hand-edit friendly), unknown keys warn.
- Token: 32 bytes via `getrandom` → hand-rolled base64url (43 chars).
- Verified: `cargo build --workspace` ✓, `cargo xtask check` ✓ (exit 0),
  `cargo check-all` ✓, `--help`/`pets` exit 0, `run` exit 1 "not implemented",
  `--version` 0.1.0, protocol crate tree = serde/serde_json/thiserror only,
  no async/windowing deps anywhere.
- Deviation: none of substance (xtask crate addition is sanctioned by the
  grand plan's `cargo xtask check`).
