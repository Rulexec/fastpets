//! Integration tests: `pet.json` fixture files (valid variants,
//! ignored/unknown-field warnings) — rejection rules are unit-tested in
//! `src/metadata.rs`.

use fastpets_pet::{
    MAX_PET_JSON_BYTES, PetMetadata, SpriteVersion, SpritesheetPath, parse_pet_json,
};

fn read_fixture(name: &str) -> Vec<u8> {
    let path = format!("tests/fixtures/{name}");
    std::fs::read(&path).unwrap_or_else(|err| panic!("cannot read {path}: {err}"))
}

#[test]
fn fixture_valid_v1() {
    let (meta, warnings) =
        parse_pet_json(&read_fixture("valid-v1.json")).expect("valid V1 pet.json");
    assert!(warnings.is_empty());
    assert_eq!(
        meta,
        PetMetadata {
            id: "hoodie-cat".to_owned(),
            display_name: "Hoodie Cat".to_owned(),
            description: "A cat in a hoodie.".to_owned(),
            spritesheet_path: SpritesheetPath::Webp,
            sprite_version: SpriteVersion::V1,
        }
    );
    let layout = meta.layout();
    assert_eq!((layout.width(), layout.height()), (1536, 1872));
}

#[test]
fn fixture_valid_v2() {
    let (meta, warnings) =
        parse_pet_json(&read_fixture("valid-v2.json")).expect("valid V2 pet.json");
    assert!(warnings.is_empty());
    assert_eq!(meta.sprite_version, SpriteVersion::V2);
    assert_eq!(meta.id, "malou");
    let layout = meta.layout();
    assert_eq!((layout.width(), layout.height()), (1536, 2288));
    assert_eq!(layout.rows, 11);
}

#[test]
fn fixture_valid_v2_svg() {
    let (meta, warnings) =
        parse_pet_json(&read_fixture("valid-v2-svg.json")).expect("valid V2 SVG pet.json");
    assert!(warnings.is_empty());
    assert_eq!(meta.spritesheet_path, SpritesheetPath::Svg);
    assert_eq!(meta.sprite_version, SpriteVersion::V2);
    assert_eq!(
        (meta.layout().width(), meta.layout().height()),
        (1536, 2288)
    );
}

#[test]
fn fixture_ignored_and_unknown_fields_warn() {
    let (meta, warnings) = parse_pet_json(&read_fixture("ignored-and-unknown.json"))
        .expect("ignorable fields must not block loading");
    assert_eq!(meta.id, "field-heavy-cat");
    assert_eq!(warnings.len(), 8, "7 known-ignored + 1 unknown field");
    for key in [
        "gazeAnchor",
        "wardrobe",
        "activities",
        "category",
        "subcategory",
        "sourceUrl",
        "xHandle",
    ] {
        assert!(
            warnings.iter().any(|w| w.contains(&format!("`{key}`"))),
            "missing warning for {key}: {warnings:?}"
        );
    }
    assert!(warnings.iter().any(|w| w.contains("`futureField`")));
}

#[test]
fn fixtures_are_well_under_the_size_cap() {
    for name in [
        "valid-v1.json",
        "valid-v2.json",
        "valid-v2-svg.json",
        "ignored-and-unknown.json",
    ] {
        let bytes = read_fixture(name);
        assert!(
            bytes.len() < MAX_PET_JSON_BYTES,
            "{name} unexpectedly large: {}",
            bytes.len()
        );
    }
}
