//! Integration tests: resolution order and listing with tempdir-backed
//! [`PetDirs`] (no external test deps — a tiny self-cleaning TempDir).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use fastpets_pet::{BUILTIN_ATLAS_WEBP, PetDirs, PetSource, list_pets, resolve_pet};

/// Self-cleaning temp directory (tests only; fastpets-pet deliberately has
/// no tempfile dependency).
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "fastpets-pet-test-{tag}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Minimal valid SVG atlas for the given grid.
fn svg_atlas(width: u32, height: u32) -> String {
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" \
         height=\"{height}\" viewBox=\"0 0 {width} {height}\">\
         <rect x=\"0\" y=\"0\" width=\"192\" height=\"208\" fill=\"#3366cc\"/></svg>"
    )
}

/// Write a pet folder with an SVG atlas; `json_id` defaults to the folder
/// name.
fn write_svg_pet(root: &Path, id: &str, display_name: &str, v2: bool, json_id: &str) -> PathBuf {
    let dir = root.join(id);
    std::fs::create_dir_all(&dir).unwrap();
    let version_field = if v2 {
        ",\n  \"spriteVersionNumber\": 2"
    } else {
        ""
    };
    let json = format!(
        "{{\n  \"id\": \"{json_id}\",\n  \"displayName\": \"{display_name}\",\n  \
         \"description\": \"\",\n  \"spritesheetPath\": \"spritesheet.svg\"{version_field}\n}}",
    );
    std::fs::write(dir.join("pet.json"), json).unwrap();
    let (width, height) = if v2 { (1536, 2288) } else { (1536, 1872) };
    std::fs::write(dir.join("spritesheet.svg"), svg_atlas(width, height)).unwrap();
    dir
}

#[test]
fn own_dir_wins_over_openpets_dir() {
    let own = TempDir::new("own-wins");
    let openpets = TempDir::new("openpets-wins");
    write_svg_pet(own.path(), "mittens", "Mittens (own)", false, "mittens");
    write_svg_pet(
        openpets.path(),
        "mittens",
        "Mittens (openpets)",
        false,
        "mittens",
    );

    let dirs = PetDirs {
        own: Some(own.path().to_path_buf()),
        openpets: Some(openpets.path().to_path_buf()),
    };
    let pet = resolve_pet("mittens", &dirs);
    assert_eq!(pet.source, PetSource::Own);
    assert_eq!(pet.metadata.display_name, "Mittens (own)");
    assert!(pet.warnings.is_empty());
}

#[test]
fn openpets_dir_used_when_own_dir_missing() {
    let openpets = TempDir::new("openpets-only");
    write_svg_pet(openpets.path(), "malou", "Malou", true, "malou");

    let dirs = PetDirs {
        own: None,
        openpets: Some(openpets.path().to_path_buf()),
    };
    let pet = resolve_pet("malou", &dirs);
    assert_eq!(pet.source, PetSource::OpenPets);
    assert_eq!(pet.metadata.id, "malou");
    assert_eq!((pet.atlas.width(), pet.atlas.height()), (1536, 2288));
}

#[test]
fn filesystem_path_takes_precedence() {
    let own = TempDir::new("path-prec");
    let elsewhere = TempDir::new("path-prec-elsewhere");
    write_svg_pet(own.path(), "mittens", "Mittens (own)", false, "mittens");
    let folder = write_svg_pet(elsewhere.path(), "dev-cat", "Dev Cat", false, "dev-cat");

    let dirs = PetDirs {
        own: Some(own.path().to_path_buf()),
        openpets: None,
    };
    let pet = resolve_pet(folder.to_str().unwrap(), &dirs);
    assert_eq!(pet.source, PetSource::Folder);
    assert_eq!(pet.metadata.display_name, "Dev Cat");
}

#[test]
fn missing_everywhere_falls_back_to_builtin() {
    let dirs = PetDirs::default();
    let pet = resolve_pet("ghost", &dirs);
    assert_eq!(pet.source, PetSource::Builtin);
    assert_eq!(pet.metadata.id, "builtin");
    assert_eq!(pet.metadata.display_name, "Hoodie Cat");
    assert_eq!((pet.atlas.width(), pet.atlas.height()), (1536, 2288));
    assert!(pet.warnings.is_empty(), "a missing id is not an error");
}

#[test]
fn broken_configured_pet_falls_back_to_builtin_with_reason() {
    let own = TempDir::new("broken");
    let dir = own.path().join("broken-cat");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("pet.json"),
        "{ \"id\": \"Not A Valid Id\", \"displayName\": \"x\", \
         \"description\": \"\", \"spritesheetPath\": \"spritesheet.svg\" }",
    )
    .unwrap();
    std::fs::write(dir.join("spritesheet.svg"), svg_atlas(1536, 1872)).unwrap();

    let dirs = PetDirs {
        own: Some(own.path().to_path_buf()),
        openpets: None,
    };
    let pet = resolve_pet("broken-cat", &dirs);
    assert_eq!(pet.source, PetSource::Builtin);
    let reason = pet
        .warnings
        .iter()
        .find(|w| w.contains("falling back"))
        .expect("a fallback warning naming the reason");
    assert!(
        reason.contains("broken-cat"),
        "warning names the pet: {reason}"
    );
    assert!(reason.contains("id"), "warning names the cause: {reason}");
}

#[test]
fn missing_atlas_falls_back_to_builtin() {
    let own = TempDir::new("no-atlas");
    let dir = own.path().join("headless");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("pet.json"),
        "{ \"id\": \"headless\", \"displayName\": \"Headless\", \
         \"description\": \"\", \"spritesheetPath\": \"spritesheet.svg\" }",
    )
    .unwrap();
    // No spritesheet.svg written.

    let dirs = PetDirs {
        own: Some(own.path().to_path_buf()),
        openpets: None,
    };
    let pet = resolve_pet("headless", &dirs);
    assert_eq!(pet.source, PetSource::Builtin);
    assert!(pet.warnings.iter().any(|w| w.contains("spritesheet.svg")));
}

#[test]
fn reserved_builtin_id_in_folder_pet_is_rejected() {
    let own = TempDir::new("reserved");
    write_svg_pet(own.path(), "impostor", "Fake Builtin", true, "builtin");

    let dirs = PetDirs {
        own: Some(own.path().to_path_buf()),
        openpets: None,
    };
    let pet = resolve_pet("impostor", &dirs);
    assert_eq!(pet.source, PetSource::Builtin);
    assert!(
        pet.warnings
            .iter()
            .any(|w| w.contains("falling back") && w.contains("builtin")),
        "a folder pet calling itself `builtin` must fall back: {:?}",
        pet.warnings
    );
}

#[test]
fn folder_name_mismatch_warns_but_loads() {
    let own = TempDir::new("mismatch");
    write_svg_pet(own.path(), "missy", "Missy", false, "mittens");

    let dirs = PetDirs {
        own: Some(own.path().to_path_buf()),
        openpets: None,
    };
    let pet = resolve_pet("missy", &dirs);
    assert_eq!(pet.source, PetSource::Own);
    assert_eq!(pet.metadata.id, "mittens");
    assert!(
        pet.warnings
            .iter()
            .any(|w| w.contains("does not match its folder name")),
        "expected a mismatch warning: {:?}",
        pet.warnings
    );
}

#[test]
fn webp_pet_folder_loads_with_bundled_atlas_bytes() {
    // Real WebP path through resolution: reuse the bundled atlas bytes as
    // the pet's spritesheet.webp (declared V2, 1536×2288).
    let own = TempDir::new("webp-pet");
    let dir = own.path().join("reused-cat");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("pet.json"),
        "{ \"id\": \"reused-cat\", \"displayName\": \"Reused Cat\", \
         \"description\": \"\", \"spritesheetPath\": \"spritesheet.webp\", \
         \"spriteVersionNumber\": 2 }",
    )
    .unwrap();
    std::fs::write(dir.join("spritesheet.webp"), BUILTIN_ATLAS_WEBP).unwrap();

    let dirs = PetDirs {
        own: Some(own.path().to_path_buf()),
        openpets: None,
    };
    let pet = resolve_pet("reused-cat", &dirs);
    assert_eq!(pet.source, PetSource::Own);
    assert_eq!((pet.atlas.width(), pet.atlas.height()), (1536, 2288));
    assert!(pet.warnings.is_empty());
}

#[test]
fn list_pets_merges_dirs_own_wins_invalid_skipped() {
    let own = TempDir::new("list-own");
    let openpets = TempDir::new("list-openpets");
    write_svg_pet(own.path(), "alma", "Alma", false, "alma");
    write_svg_pet(
        openpets.path(),
        "alma",
        "Alma (openpets copy)",
        false,
        "alma",
    );
    write_svg_pet(openpets.path(), "beta", "Beta", false, "beta");
    // An invalid pet (bad pet.json) must be skipped from the listing.
    let broken = own.path().join("broken");
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::write(broken.join("pet.json"), "not json").unwrap();
    std::fs::write(broken.join("spritesheet.svg"), svg_atlas(1536, 1872)).unwrap();
    // A folder missing its atlas must be skipped too.
    let headless = openpets.path().join("headless");
    std::fs::create_dir_all(&headless).unwrap();
    std::fs::write(
        headless.join("pet.json"),
        "{ \"id\": \"headless\", \"displayName\": \"Headless\", \
         \"description\": \"\", \"spritesheetPath\": \"spritesheet.svg\" }",
    )
    .unwrap();

    let dirs = PetDirs {
        own: Some(own.path().to_path_buf()),
        openpets: Some(openpets.path().to_path_buf()),
    };
    let listing = list_pets(&dirs);
    let summary: Vec<(String, PetSource)> = listing
        .into_iter()
        .map(|pet| (pet.id, pet.source))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("alma".to_owned(), PetSource::Own),
            ("beta".to_owned(), PetSource::OpenPets),
            ("builtin".to_owned(), PetSource::Builtin),
        ]
    );
}

#[test]
fn list_pets_with_no_dirs_yields_only_builtin() {
    let listing = list_pets(&PetDirs::default());
    assert_eq!(listing.len(), 1);
    assert_eq!(listing[0].id, "builtin");
    assert_eq!(listing[0].source, PetSource::Builtin);
    assert_eq!(PetSource::Builtin.as_str(), "builtin");
    assert_eq!(PetSource::Own.as_str(), "own");
    assert_eq!(PetSource::OpenPets.as_str(), "openpets");
}
