# Plan 03 — Pet Format and Assets

> Load OpenPets-format pet packages (`pet.json` + spritesheet atlas),
> decode them to RGBA, and drive frame selection from the ported state
> table. Pure crate `fastpets-pet`. Target milestone: **M1**.

## Goal

Given any pet folder in the supported format (or the bundled built-in atlas), fastpets can:

1. Parse and validate `pet.json`.
2. Decode `spritesheet.webp` (or rasterize `spritesheet.svg`) into an RGBA
   buffer with exact expected dimensions.
3. Answer "which atlas cell do I draw for sprite state S at elapsed time t,
   and when is the next frame boundary" — pure math, no windowing.

## `pet.json` schema (fastpets subset)

Accept and validate:

| Field | Rule |
|---|---|
| `id` | `^[a-z0-9][a-z0-9_-]{0,63}$`, not `builtin` (relaxed for folder imports: warn, don't reject, if mismatch with folder name) |
| `displayName` | 1–80 chars, trimmed, non-empty |
| `description` | 0–500 chars (unused, validated only) |
| `spritesheetPath` | exactly `"spritesheet.webp"` or `"spritesheet.svg"` |
| `spriteVersionNumber` | optional; if present must be `2` (absence = V1) |

Ignore with a warning: `gazeAnchor`, `wardrobe`, `activities`, `category`,
`subcategory`, `sourceUrl`, `xHandle`, and any unknown keys. (fastpets has
no gaze/outfits/activities; ignoring keeps every existing package loadable.)

Reject: unparseable JSON, atlas file missing, wrong file kind vs
`spritesheetPath`, size > 100 MB.

## Atlas layouts

Frame cell: **192×208 px**. Grid: **8 columns**.

| Version | Marker | Grid | Exact size | Rows used |
|---|---|---|---|---|
| V1 | no `spriteVersionNumber` | 8×9 | 1536×1872 | rows 0–8 |
| V2 | `spriteVersionNumber: 2` | 8×11 | 1536×2288 | rows 0–8 (+9–10 gaze, unused; neutral pose row 0 col 6 unused) |

Decode rules:

- **WebP**: `image` crate → `RgbaImage`; assert decoded size equals the
  expected exact size for the declared version; assert has alpha channel
  (V2 requires alpha — apply to both versions here, since pets
  without alpha are broken on any transparent window). Single-image only.
- **SVG**: rasterize with `resvg` at the *intrinsic* size; the SVG must
  declare explicit width/height and a `viewBox="0 0 1536 1872|2288"`
  matching the layout — validate before rendering (parse with `usvg`,
  inspect width/height/viewbox), render to RGBA. Skip the
  full SVG element profile validation (scripts etc. are inert under resvg);
  document the relaxation.

Cell coordinates: `cell(row, col) -> (x, y) = (col * 192, row * 208)`.

## Sprite state table (ported verbatim)

```rust
pub enum SpriteState { Idle, RunningRight, RunningLeft, Waving, Jumping, Failed, Waiting, Running, Review }

pub struct SpriteStateDef { pub row: u32, pub frames: u32, pub duration_ms: u32, pub iterations: Iterations }
pub enum Iterations { Infinite, Times(u32) }
```

| State | row | frames | duration_ms | iterations |
|---|---|---|---|---|
| Idle | 0 | 6 | 5500 | ∞ |
| RunningRight | 1 | 8 | 1060 | 1* |
| RunningLeft | 2 | 8 | 1060 | 1* |
| Waving | 3 | 4 | 700 | 2 |
| Jumping | 4 | 5 | 840 | 2 |
| Failed | 5 | 8 | 1220 | 2 |
| Waiting | 6 | 6 | 1010 | ∞ |
| Running | 7 | 6 | 820 | ∞ |
| Review | 8 | 6 | 1030 | ∞ |

\* Directional rows carry no `iterations` field (a missing field means
infinite, but directional
rows are only used while moving). fastpets has no roaming; the directional
states are carried for completeness and are never selected. Encode them as
`Infinite` to match `isLoopingSpriteState`, and add a debug_assert they are
never requested.

## Reaction → sprite state mapping (ported verbatim)

```rust
pub fn sprite_state_for_reaction(r: Reaction) -> SpriteState
```

| Reaction | SpriteState | Kind |
|---|---|---|
| idle | Idle | looping |
| thinking | Review | looping |
| working | Running | looping |
| editing | Running | looping |
| running | Running | looping |
| testing | Waiting | looping |
| waiting | Waiting | looping |
| waving | Waving | one-shot |
| success | Jumping | one-shot |
| error | Failed | one-shot |
| celebrating | Jumping | one-shot |

Looping vs one-shot classification derives from the table's `iterations`
(`isLoopingSpriteState` port) — do not hardcode a second list.

Reference cadences for perf expectations: Idle ≈ 1.09 fps, Running ≈ 7.3
fps, Waiting ≈ 5.9 fps, Review ≈ 5.8 fps.

## Frame math (pure functions, exhaustively tested)

```rust
/// Column currently visible for `state` given `phase_ms` since the state
/// (re)started. Plays `iterations` rounds then parks on the last frame.
pub fn frame_column(def: &SpriteStateDef, phase_ms: u32) -> u32;

/// Milliseconds from `phase_ms` until the next frame boundary (None when
/// a finite animation has fully finished).
pub fn ms_to_next_frame(def: &SpriteStateDef, phase_ms: u32) -> Option<u32>;

/// Total on-screen lifetime of a finite animation, ms (duration × iterations).
pub fn animation_ms(def: &SpriteStateDef) -> u32;
```

## Pet resolution order

`resolve_pet(configured: &str, dirs: &PetDirs) -> LoadedPet`:

1. If `configured` is a filesystem path to a folder → load from there.
2. `~/.config/fastpets/pets/<id>/` (own pets dir; `id = configured`).
3. `~/Library/Application Support/openpets/pets/<id>/` (openpets installed
   pets; same `pet.json` + atlas contract).
4. `builtin` or anything failed above → **bundled built-in**: the MIT
   `default-pet-spritesheet.webp` (1536×2288, V2 Hoodie Cat) copied from
   `apps/desktop/assets/` upstream, embedded via
   `include_bytes!` and synthesized `pet.json` metadata (`id: "builtin"`,
   `displayName: "Hoodie Cat"`).

`fastpets pets` (CLI) lists every id found in 2–3 plus `builtin`, with its
source. A pet that fails validation is skipped from listing, and if it was
the configured pet, resolution **falls back to builtin** with a `warn!`
log naming the reason — a broken pet must never leave fastpets without a
window sprite (a built-in fallback that always works).

## Tasks

1. Types + table + mapping + frame math with unit tests (table-driven; every
   state × boundary phases 0, 1, mid, last-frame, post-finite-end).
2. `pet.json` parsing/validation with serde + fixture tests (valid V1, valid
   V2, SVG path, unknown fields ignored, each rejection rule).
3. WebP decode + dimension/alpha checks (test: the bundled atlas decodes to
   exactly 1536×2288 with alpha).
4. SVG rasterize path + viewBox validation (fixtures: a minimal hand-written
   1536×1872 SVG; reject a wrong-size viewBox).
5. Resolution order with tempdir-backed `PetDirs` (own dir wins over
   openpets dir; missing everywhere → builtin; broken configured pet →
   builtin + logged reason).
6. Copy the built-in atlas into `fastpets-pet/assets/` with a
   `THIRD_PARTY_NOTICES.md` crediting OpenPets (MIT, 2026).

## Verification

- `cargo test -p fastpets-pet` green; clippy clean.
- Manual: `cargo run --example dump-atlas` (tiny example binary) writes the
  decoded RGBA of the bundled atlas to a PNG; eyeball it against the source
  WebP (row 7 = run cycle cells).

## Out of scope

- Gaze rows 9–10, neutral pose selection, wardrobe/outfits, activity strips
  (documented non-goals).
- Full SVG element profile validation and ZIP packaging/install flows.

## Outcome (2026-11-01)

**Complete — M1 (assets half) green.** 66 tests in
`fastpets-pet`, clippy/fmt clean.

- Modules: `reaction.rs`, `sprite_state.rs` (verbatim table incl. waiting
  1010 ms verified against `app-state-core.ts`), `layout.rs`, `metadata.rs`,
  `decode.rs`, `builtin.rs`, `resolve.rs`; bundled atlas byte-identical
  (sha256 checked) with `THIRD_PARTY_NOTICES.md`.
- Frame-math convention pinned: `frame_duration = duration_ms / frames`
  (integer); boundary phase → column already advanced, next = full frame;
  finite animation parks on its last frame; `animation_ms(Infinite)` =
  `u32::MAX`. Exhaustive per-state phase tables incl. u32::MAX overflow.
- Directional rows encoded `Infinite` (per `isLoopingSpriteState` port) with
  debug_assert guard in `frame_column_for_state`.
- Alpha check NOT relaxed: bundled Hoodie Cat passes RGBA + real-transparency
  checks; both enforced for WebP and SVG.
- `Reaction` kept as fastpets-pet's own enum at this stage (canonical home is
  fastpets-protocol per plan 04); plan 05 bridges the two in fastpets-state.
- `PetDirs::from_env` lives in the bin (`pets_cmd.rs`) to keep `dirs` out of
  fastpets-pet per the plan-01 crate contract; `resolve_pet` never fails —
  falls back to builtin with reason-warnings for the caller to log.
- `dump-atlas` example verified: 1536×2288 PNG; `fastpets pets` →
  `builtin	builtin`.
- Listing validates pet.json + atlas presence/size but skips pixel-decode
  (cheap listing; full validation on resolution) — documented in code.
