//! `pet.json` parsing, atlas layout model (V1/V2), spritesheet decode to
//! RGBA, reaction→sprite-state mapping, the openpets sprite state table
//! with frame timing math, and pet resolution/discovery (own dir →
//! openpets dir → bundled builtin).
//!
//! Pure crate: no windowing, no network, no logging, no global state —
//! warnings are returned as strings and callers decide what to do with
//! them. All frame math is timestamp-driven and unit-testable.
//!
//! `Reaction` and `SpriteState` are fastpets-local copies of the openpets
//! wire enums; plan 05 unifies `Reaction` with `fastpets-protocol`.

mod builtin;
mod decode;
mod ink;
mod layout;
mod metadata;
mod reaction;
mod resolve;
mod sprite_state;

// `image::RgbaImage` is part of this crate's public API (`LoadedPet.atlas`,
// `decode_atlas`), so re-export the crate for downstream users and tests.
pub use image;

pub use builtin::{BUILTIN_ATLAS_WEBP, builtin_metadata};
pub use decode::{DecodeError, MAX_SPRITESHEET_BYTES, MAX_SVG_SPRITESHEET_BYTES, decode_atlas};
pub use ink::{InkMetric, InkMetrics};
pub use layout::{AtlasLayout, COLUMNS, FRAME_HEIGHT, FRAME_WIDTH, SpriteVersion, cell};
pub use metadata::{
    MAX_PET_JSON_BYTES, PetJsonError, PetMetadata, SpritesheetPath, parse_pet_json,
};
pub use reaction::{ALL_REACTIONS, ParseReactionError, Reaction};
pub use resolve::{
    DiscoveredPet, LoadPetError, LoadedPet, PetDirs, PetSource, list_pets, load_pet_folder,
    resolve_pet,
};
pub use sprite_state::{
    ALL_SPRITE_STATES, Iterations, ParseSpriteStateError, SpriteState, SpriteStateDef,
    animation_ms, frame_column, frame_column_for_state, is_looping, ms_to_next_frame,
    sprite_state_def, sprite_state_for_reaction,
};

#[cfg(test)]
mod tests {
    #[test]
    fn smoke() {
        assert_eq!(env!("CARGO_PKG_NAME"), "fastpets-pet");
    }
}
