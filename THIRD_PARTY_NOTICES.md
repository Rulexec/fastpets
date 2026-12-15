# Third-party notices (repository root)

fastpets itself is MIT. This file covers the whole repository; the
bundled-asset provenance lives in
[`crates/fastpets-pet/THIRD_PARTY_NOTICES.md`](crates/fastpets-pet/THIRD_PARTY_NOTICES.md)
and is summarized here.

## OpenPets (MIT, Copyright (c) 2026 OpenPets)

fastpets is a Rust rewrite of a slice of
[OpenPets](https://github.com/OpenPetsHQ/openpets) (checked out at
`perf-fixes`, 2026-11-01), and the following material is derived from or
copied out of its source tree (`apps/desktop/src/*`):

- **Bundled atlas** — `crates/fastpets-pet/assets/default-pet-spritesheet.webp`
  (Hoodie Cat, 1536×2288 V2 spritesheet) copied verbatim from
  `apps/desktop/assets/default-pet-spritesheet.webp`. See the
  [in-crate notice](crates/fastpets-pet/THIRD_PARTY_NOTICES.md) for
  provenance and license link.
- **Reaction vocabulary** — the 11-value `allowedReactions` enum, ported
  verbatim (wire strings unchanged) from
  `apps/desktop/src/local-ipc-protocol.ts`.
- **State table and reaction→animation mapping** — per-state sprite
  row/frame-count/duration/iteration table and `defaultReactionToSpriteState`
  mapping, ported from `apps/desktop/src/reaction-animation-mapping.ts`
  (`defaultPetSprite.states`).
- **Atlas layouts** — V1 (8×9, 1536×1872) and V2 (8×11, 1536×2288) grid
  geometry, from `apps/desktop/src/codex-pets-core.ts`
  (`codexV1SpriteLayout` / `codexV2SpriteLayout`).
- **Bubble duration policy** — base 4 s (5 s success·error), +70 ms/char,
  12 s cap, from `apps/desktop/src/pet-transient-policy.ts`.
- **Status badge labels** — the pill label set (Thinking, Working,
  Editing, Testing, Waiting, Done, Oops, Hi), from
  `apps/desktop/src/pet-window-render.ts` (`getStatusBadge`).
- **Alpha hit-testing policy** — the opaque-pixel drag/click-through
  constants and rules (alpha threshold 64, 3×3 sampling neighborhood,
  flip-aware cursor→spritesheet mapping, fail-open-on-error), ported
  from `apps/desktop/src/pet-alpha-hit-test.ts` into
  `crates/fastpets-render/src/hittest.rs` (plan 08).
- **Status-bar show/hide pattern** — the label-flipping Hide/Show toggle
  item (label refreshed eagerly in the same code path that flips
  visibility) and quit item, ported in spirit from
  `apps/desktop/src/tray.ts` +
  `apps/desktop/src/default-pet-controller.ts` into
  `crates/fastpets-render/src/status_item.rs` (plan 09; native
  `NSStatusItem` replaces Electron's `Tray`, and hidden-stays-hidden
  deliberately diverges from OpenPets' agent-activity auto-show).

License: MIT, Copyright (c) 2026 OpenPets —
<https://github.com/OpenPetsHQ/openpets/blob/main/LICENSE>.
Deliberately **not** carried over: OpenPets' state-expiry semantics
(`busyStatusBadgeMs = 120_000`, transient-display timers) — that behavior
is the bug fastpets exists to fix.

## Rust crate dependencies

fastpets vendors no Rust dependencies; everything is resolved from
crates.io at build time. The authoritative per-crate inventory is
`Cargo.lock` (inspect with `cargo license`-style tooling or
`cargo metadata`); there is deliberately no vendored license tree in this
repo.

Status at v0.1.0 (spot-checked 2026-11-02 against the workspace resolve):
every dependency is permissively licensed — the bulk are MIT or
MIT OR Apache-2.0, with Apache-2.0, BSD-2-Clause, BSD-3-Clause, Zlib,
ISC, 0BSD, CC0-1.0, Unlicense OR MIT, and Unicode-3.0 (as part of
`unicode-ident`'s MIT/Apache-2.0/Unicode-3.0 triple) also present, plus
one MPL-2.0 crate (`option-ext`) and one dual-licensed
Apache-2.0 OR GPL-2.0-only crate (`self_cell`, satisfied under
Apache-2.0). No strong-copyleft (GPL/LGPL/AGPL) dependency is reachable
from the fastpets build.

## Fonts

None bundled. Text (pill labels, bubbles) is rendered with `cosmic-text`
using the system font database at runtime.
