//! Pet resolution and discovery.
//!
//! Resolution order (plan 03):
//! 1. `configured` names an existing folder on disk → load from there.
//! 2. `<own pets dir>/<configured>/` (fastpets' own pets dir).
//! 3. `<openpets pets dir>/<configured>/` (installed openpets pets).
//! 4. Anything failed or missing above → the bundled built-in.
//!
//! A pet that fails validation never fails resolution: the fallback to
//! builtin captures a warning string naming the reason (this crate does not
//! log; callers do). Folder-name/`pet.json id` mismatches warn but still
//! load (relaxed folder imports); the literal id `builtin` is reserved and
//! rejected.

use std::path::{Path, PathBuf};

use image::RgbaImage;

use crate::builtin::{BUILTIN_ATLAS_WEBP, builtin_metadata};
use crate::decode::{DecodeError, MAX_SPRITESHEET_BYTES, decode_atlas};
use crate::layout::AtlasLayout;
use crate::metadata::{PetJsonError, PetMetadata, SpritesheetPath, parse_pet_json};

/// Where resolved/discovered pets come from. Own dir wins over the openpets
/// dir; the bundled builtin is the last resort.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PetSource {
    /// An explicit filesystem path (resolution only; never listed).
    Folder,
    /// fastpets' own pets dir (`<config>/fastpets/pets/<id>/`).
    Own,
    /// openpets' installed pets dir (`…/openpets/pets/<id>/`).
    OpenPets,
    /// The bundled built-in Hoodie Cat.
    Builtin,
}

impl PetSource {
    /// Stable short tag used by the CLI listing (`own|openpets|builtin`).
    pub const fn as_str(self) -> &'static str {
        match self {
            PetSource::Folder => "folder",
            PetSource::Own => "own",
            PetSource::OpenPets => "openpets",
            PetSource::Builtin => "builtin",
        }
    }
}

impl std::fmt::Display for PetSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Injected base directories for resolution and discovery (tests use
/// tempdirs; the bin builds this from `dirs` — `PetDirs::from_env` lives in
/// the binary on purpose, plan 01 keeps `dirs` out of this crate).
#[derive(Debug, Clone, Default)]
pub struct PetDirs {
    /// fastpets' own pets root (`<config dir>/fastpets/pets/`), if any.
    pub own: Option<PathBuf>,
    /// openpets' installed pets root (`<data dir>/openpets/pets/`), if any.
    pub openpets: Option<PathBuf>,
}

/// A fully loaded pet: validated metadata, decoded RGBA atlas, origin, and
/// any non-fatal warnings collected along the way.
#[derive(Debug, Clone)]
pub struct LoadedPet {
    /// Validated `pet.json` metadata (synthesized for builtin).
    pub metadata: PetMetadata,
    /// Where this pet came from.
    pub source: PetSource,
    /// Decoded atlas, exact dimensions for `metadata.sprite_version`.
    pub atlas: RgbaImage,
    /// Non-fatal warnings (ignored fields, folder-name mismatches, fallback
    /// reasons). Fatal problems surface here only as fallback-to-builtin
    /// reasons; callers log them.
    pub warnings: Vec<String>,
}

/// One entry of `fastpets pets` listing output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredPet {
    /// Pet id (the folder name on disk; `builtin` for the bundled pet).
    pub id: String,
    /// Where this pet resolves from.
    pub source: PetSource,
}

/// A pet folder failed to load.
#[derive(Debug, thiserror::Error)]
pub enum LoadPetError {
    /// `pet.json` could not be read.
    #[error("cannot read pet.json: {0}")]
    PetJsonIo(#[from] std::io::Error),
    /// `pet.json` failed validation.
    #[error("{0}")]
    Json(#[from] PetJsonError),
    /// The declared atlas file could not be read.
    #[error("cannot read {0}: {1}")]
    AtlasIo(String, std::io::Error),
    /// The atlas failed decode validation.
    #[error("{0}")]
    Decode(#[from] DecodeError),
}

/// Load one pet package folder: `pet.json` + the declared atlas.
///
/// Returns the metadata, the decoded atlas, and warnings (ignored keys, and
/// a warning if the `pet.json` id does not match the folder name).
pub fn load_pet_folder(dir: &Path) -> Result<(PetMetadata, RgbaImage, Vec<String>), LoadPetError> {
    let mut warnings = Vec::new();

    let json_bytes = std::fs::read(dir.join("pet.json"))?;
    let (metadata, mut json_warnings) = parse_pet_json(&json_bytes)?;
    warnings.append(&mut json_warnings);

    if let Some(folder_name) = dir.file_name().and_then(|name| name.to_str())
        && metadata.id != folder_name
    {
        warnings.push(format!(
            "pet id `{}` does not match its folder name `{folder_name}` \
             (continuing; openpets would reject this)",
            metadata.id
        ));
    }

    let atlas_name = metadata.spritesheet_path.as_str();
    let atlas_bytes = std::fs::read(dir.join(atlas_name))
        .map_err(|err| LoadPetError::AtlasIo(atlas_name.to_owned(), err))?;
    let atlas = decode_atlas(&atlas_bytes, metadata.spritesheet_path, metadata.layout())?;

    Ok((metadata, atlas, warnings))
}

/// Resolve `configured` to a loaded pet, always succeeding via the bundled
/// builtin (plan 03's resolution order). Warnings name every fallback.
pub fn resolve_pet(configured: &str, dirs: &PetDirs) -> LoadedPet {
    let mut warnings = Vec::new();

    let candidates: Vec<(PetSource, PathBuf)> = if Path::new(configured).is_dir() {
        vec![(PetSource::Folder, PathBuf::from(configured))]
    } else {
        [
            (&dirs.own, PetSource::Own),
            (&dirs.openpets, PetSource::OpenPets),
        ]
        .into_iter()
        .filter_map(|(base, source)| {
            let dir = base.as_ref()?.join(configured);
            dir.is_dir().then_some((source, dir))
        })
        .collect()
    };

    for (source, dir) in candidates {
        match load_pet_folder(&dir) {
            Ok((metadata, atlas, mut load_warnings)) => {
                warnings.append(&mut load_warnings);
                return LoadedPet {
                    metadata,
                    source,
                    atlas,
                    warnings,
                };
            }
            Err(reason) => warnings.push(format!(
                "pet `{configured}` from {} failed to load ({reason}); \
                 falling back to the builtin pet",
                dir.display()
            )),
        }
    }

    builtin_fallback(warnings)
}

/// Every discoverable pet: valid entries from the own and openpets dirs
/// (own dir wins on duplicate ids; entries failing `pet.json`/atlas-presence
/// validation are skipped) plus the bundled builtin, sorted by id with
/// `builtin` last.
pub fn list_pets(dirs: &PetDirs) -> Vec<DiscoveredPet> {
    let mut discovered: Vec<DiscoveredPet> = Vec::new();
    let mut seen: Vec<String> = Vec::new();

    for (base, source) in [
        (&dirs.own, PetSource::Own),
        (&dirs.openpets, PetSource::OpenPets),
    ] {
        let Some(root) = base.as_ref().filter(|root| root.is_dir()) else {
            continue;
        };
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        let mut ids: Vec<String> = entries
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.path().is_dir())
            .filter_map(|entry| {
                let name = entry.file_name();
                let name = name.to_str()?;
                quick_validate(&entry.path()).map(|_| name.to_owned())
            })
            .collect();
        ids.sort();
        for id in ids {
            if seen.contains(&id) {
                continue;
            }
            seen.push(id.clone());
            discovered.push(DiscoveredPet { id, source });
        }
    }

    discovered.push(DiscoveredPet {
        id: "builtin".to_owned(),
        source: PetSource::Builtin,
    });
    discovered
}

/// Listing-time validation: `pet.json` must parse and the declared atlas
/// must exist within the size cap. Pixel decode is deliberately skipped —
/// a listing must stay cheap; full validation happens on resolution.
fn quick_validate(dir: &Path) -> Option<()> {
    let json = std::fs::read(dir.join("pet.json")).ok()?;
    let (metadata, _) = parse_pet_json(&json).ok()?;
    let atlas = dir.join(metadata.spritesheet_path.as_str());
    if !atlas.is_file() {
        return None;
    }
    let size = atlas.metadata().ok()?.len();
    if size > MAX_SPRITESHEET_BYTES as u64 {
        return None;
    }
    Some(())
}

/// The never-failing fallback: bundled metadata + embedded atlas.
fn builtin_fallback(warnings: Vec<String>) -> LoadedPet {
    let metadata = builtin_metadata();
    let atlas = decode_atlas(BUILTIN_ATLAS_WEBP, SpritesheetPath::Webp, AtlasLayout::v2())
        .expect("the bundled builtin atlas must decode (embedded at compile time)");
    LoadedPet {
        metadata,
        source: PetSource::Builtin,
        atlas,
        warnings,
    }
}
