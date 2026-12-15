# Third-party notices

## `assets/default-pet-spritesheet.webp`

The bundled built-in pet atlas (Hoodie Cat, 1536×2288 V2 spritesheet) is
copied verbatim from the OpenPets project:

- Source: `apps/desktop/assets/default-pet-spritesheet.webp`
  (<https://github.com/OpenPetsHQ/openpets>, `perf-fixes` checkout)
- License: MIT, Copyright (c) 2026 OpenPets (see
  <https://github.com/OpenPetsHQ/openpets/blob/main/LICENSE>)

The file is embedded into the `fastpets-pet` crate via `include_bytes!`
(`BUILTIN_ATLAS_WEBP`) and used as the always-available fallback pet, mirroring
OpenPets' built-in fallback philosophy.
