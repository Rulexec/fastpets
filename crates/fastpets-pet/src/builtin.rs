//! The bundled built-in pet: OpenPets' MIT-licensed Hoodie Cat (V2,
//! 1536×2288). Always available as the fallback so fastpets never starts
//! without a window sprite — same philosophy as openpets' built-in pet.

use crate::layout::SpriteVersion;
use crate::metadata::{PetMetadata, SpritesheetPath};

/// The bundled V2 Hoodie Cat spritesheet, embedded at compile time.
/// Copied verbatim from openpets `apps/desktop/assets/` (MIT, 2026) — see
/// `THIRD_PARTY_NOTICES.md` next to this crate's manifest.
pub static BUILTIN_ATLAS_WEBP: &[u8] = include_bytes!("../assets/default-pet-spritesheet.webp");

/// Synthesized metadata for the bundled pet (openpets `builtInPet`:
/// id `builtin`, displayName `Hoodie Cat`; the atlas is the V2 grid).
pub fn builtin_metadata() -> PetMetadata {
    PetMetadata {
        id: "builtin".to_owned(),
        display_name: "Hoodie Cat".to_owned(),
        description: String::new(),
        spritesheet_path: SpritesheetPath::Webp,
        sprite_version: SpriteVersion::V2,
    }
}
