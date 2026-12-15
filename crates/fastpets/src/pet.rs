//! Shared pet resolution for both run paths (plan 07): config `pet.id`
//! (or the `--pet` CLI override, which wins for this run) →
//! [`fastpets_pet::resolve_pet`] over the real [`PetDirs`] — path-like
//! ids load from the folder, then own dir, openpets dir, builtin
//! fallback. Resolution NEVER fails: a broken or missing pet falls back
//! to the bundled builtin with a `warn!` naming the reason (a merely
//! missing id is the documented quiet fallback, plan 03).

use fastpets_pet::{LoadedPet, PetSource};
use fastpets_protocol::PetInfo;

/// Resolve `configured` against the runtime pet dirs, logging every
/// non-fatal warning (fallback reasons, relaxed-folder import notes) at
/// `warn!`. Always returns a usable pet.
pub fn resolve(configured: &str) -> LoadedPet {
    let loaded = fastpets_pet::resolve_pet(configured, &crate::pets_cmd::pet_dirs());
    for warning in &loaded.warnings {
        tracing::warn!("pet resolution: {warning}");
    }
    loaded
}

/// The pet info for the server's `status`: id + display name from the
/// loaded metadata, `builtin` set when the fallback bundled pet is
/// actually serving.
pub fn info(loaded: &LoadedPet) -> PetInfo {
    PetInfo {
        id: loaded.metadata.id.clone(),
        display_name: loaded.metadata.display_name.clone(),
        builtin: loaded.source == PetSource::Builtin,
    }
}
