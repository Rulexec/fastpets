//! `fastpets pets`: list every discoverable pet id and its source
//! (`own|openpets|builtin`), plan 03.

use std::process::ExitCode;

use fastpets_pet::PetDirs;

/// Build the runtime pet directories from the platform locations
/// (`PetDirs::from_env` lives here, not in `fastpets-pet`, to keep the
/// `dirs` dependency out of the pure crate):
/// - own: `<config dir>/fastpets/pets/`
/// - openpets: `<data dir>/openpets/pets/` — on macOS this is
///   `~/Library/Application Support/openpets/pets/`, where the openpets
///   desktop app installs pets.
pub fn pet_dirs() -> PetDirs {
    PetDirs {
        own: dirs::config_dir().map(|dir| dir.join("fastpets").join("pets")),
        openpets: dirs::data_dir().map(|dir| dir.join("openpets").join("pets")),
    }
}

/// Print one `<id>\t<source>` line per discovered pet. Always exits 0: a
/// broken pet is skipped from the listing, never fatal (the same pets also
/// never break `run`, which falls back to the builtin).
pub fn run() -> ExitCode {
    for pet in fastpets_pet::list_pets(&pet_dirs()) {
        println!("{}\t{}", pet.id, pet.source.as_str());
    }
    ExitCode::SUCCESS
}
