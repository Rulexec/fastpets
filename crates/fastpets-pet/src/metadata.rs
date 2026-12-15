//! `pet.json` parsing and validation (fastpets subset of the openpets
//! `CodexPetMetadata` contract, `codex-pets-core.ts` + `install-pet`).
//!
//! Field rules (plan 03):
//! - `id`: `^[a-z0-9][a-z0-9_-]{0,63}$` and not `builtin`. A mismatch
//!   between `id` and the containing folder name is a *warning* (relaxed
//!   folder imports), handled by the resolver, not this parser.
//! - `displayName`: 1–80 chars, trimmed, non-empty.
//! - `description`: 0–500 chars (validated only, unused).
//! - `spritesheetPath`: exactly `spritesheet.webp` or `spritesheet.svg`.
//! - `spriteVersionNumber`: optional; if present must be the integer `2`.
//!
//! Known-but-unsupported keys (`gazeAnchor`, `wardrobe`, `activities`,
//! `category`, `subcategory`, `sourceUrl`, `xHandle`) and any unknown keys
//! are ignored **with a warning** so every existing openpets package stays
//! loadable. Warnings are returned alongside the metadata; this crate never
//! logs.

use crate::layout::SpriteVersion;

/// Hard cap on `pet.json` size (openpets `maxCodexPetJsonBytes`).
pub const MAX_PET_JSON_BYTES: usize = 128 * 1024;

/// Which atlas file a pet declares (`pet.json.spritesheetPath`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpritesheetPath {
    /// `spritesheet.webp` (single-image WebP).
    Webp,
    /// `spritesheet.svg` (static vector atlas).
    Svg,
}

impl SpritesheetPath {
    /// The exact `pet.json` string for this path kind.
    pub const fn as_str(self) -> &'static str {
        match self {
            SpritesheetPath::Webp => "spritesheet.webp",
            SpritesheetPath::Svg => "spritesheet.svg",
        }
    }
}

impl std::fmt::Display for SpritesheetPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for SpritesheetPath {
    type Err = PetJsonError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "spritesheet.webp" => Ok(Self::Webp),
            "spritesheet.svg" => Ok(Self::Svg),
            _ => Err(PetJsonError::InvalidSpritesheetPath),
        }
    }
}

/// Validated `pet.json` metadata (fastpets subset).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PetMetadata {
    /// Install id; matches `^[a-z0-9][a-z0-9_-]{0,63}$`, never `builtin`.
    pub id: String,
    /// Human-readable name (trimmed, 1–80 chars).
    pub display_name: String,
    /// Free text (trimmed, ≤ 500 chars; unused by fastpets).
    pub description: String,
    /// Which atlas file the package ships.
    pub spritesheet_path: SpritesheetPath,
    /// V1 when `spriteVersionNumber` is absent, V2 when it is `2`.
    pub sprite_version: SpriteVersion,
}

impl PetMetadata {
    /// The expected atlas grid for this pet.
    pub fn layout(&self) -> crate::layout::AtlasLayout {
        crate::layout::AtlasLayout::for_version(self.sprite_version)
    }
}

/// A `pet.json` validation failure.
#[derive(Debug, thiserror::Error)]
pub enum PetJsonError {
    /// File exceeds [`MAX_PET_JSON_BYTES`].
    #[error("pet.json is larger than the 128 KiB limit")]
    TooLarge,
    /// Not valid JSON, a wrong scalar type, or a missing required field.
    #[error("pet.json is malformed: {0}")]
    Malformed(#[from] serde_json::Error),
    /// `id` does not match `^[a-z0-9][a-z0-9_-]{0,63}$`.
    #[error("pet.json field `id` must match ^[a-z0-9][a-z0-9_-]{{0,63}}$")]
    InvalidId,
    /// `id` is the reserved `builtin`.
    #[error("pet.json field `id` must not be `builtin` (reserved for the bundled pet)")]
    ReservedId,
    /// `displayName` is missing, empty after trimming, or longer than 80 chars.
    #[error("pet.json field `displayName` must be 1-80 characters, non-empty after trimming")]
    InvalidDisplayName,
    /// `description` is longer than 500 chars.
    #[error("pet.json field `description` must be at most 500 characters")]
    InvalidDescription,
    /// `spritesheetPath` is neither `spritesheet.webp` nor `spritesheet.svg`.
    #[error(
        "pet.json field `spritesheetPath` must be exactly \"spritesheet.webp\" or \"spritesheet.svg\""
    )]
    InvalidSpritesheetPath,
    /// `spriteVersionNumber` is present but not the integer `2`.
    #[error("pet.json field `spriteVersionNumber` must be 2 when provided")]
    InvalidSpriteVersion,
}

/// The five fields fastpets consumes.
const KNOWN_KEYS: &[&str] = &[
    "id",
    "displayName",
    "description",
    "spritesheetPath",
    "spriteVersionNumber",
];

/// Openpets keys fastpets knowingly ignores (gaze, outfits, activities,
/// catalog grouping, and attribution).
const IGNORED_KEYS: &[&str] = &[
    "gazeAnchor",
    "wardrobe",
    "activities",
    "category",
    "subcategory",
    "sourceUrl",
    "xHandle",
];

/// Raw serde shape; unknown fields are ignored here and reported as
/// warnings by [`parse_pet_json`] instead.
#[derive(serde::Deserialize)]
struct RawPetJson {
    id: String,
    #[serde(rename = "displayName")]
    display_name: String,
    description: String,
    #[serde(rename = "spritesheetPath")]
    spritesheet_path: String,
}

/// Parse and validate a `pet.json` document.
///
/// Returns the validated metadata plus a warning per ignored/unknown key
/// (in key order — alphabetical, since `serde_json` sorts object keys).
pub fn parse_pet_json(bytes: &[u8]) -> Result<(PetMetadata, Vec<String>), PetJsonError> {
    if bytes.len() > MAX_PET_JSON_BYTES {
        return Err(PetJsonError::TooLarge);
    }
    let value: serde_json::Value = serde_json::from_slice(bytes)?;
    let warnings = collect_warnings(&value);
    // Pull `spriteVersionNumber` out of the map so an explicit null stays
    // distinguishable from an absent key (`Option` would collapse both) —
    // openpets' `Object.hasOwn` check rejects both null and any non-2 value.
    let version_value = value
        .as_object()
        .and_then(|map| map.get("spriteVersionNumber"))
        .cloned();

    let raw: RawPetJson = serde_json::from_value(value)?;

    if !is_valid_pet_id(&raw.id) {
        return Err(PetJsonError::InvalidId);
    }
    if raw.id == "builtin" {
        return Err(PetJsonError::ReservedId);
    }
    if raw.display_name.trim().is_empty() || raw.display_name.chars().count() > 80 {
        return Err(PetJsonError::InvalidDisplayName);
    }
    if raw.description.chars().count() > 500 {
        return Err(PetJsonError::InvalidDescription);
    }
    let spritesheet_path = raw.spritesheet_path.parse()?;
    // Absence means V1; presence requires the exact integer 2 (an explicit
    // null, a JSON `2.0`, or `"2"` is rejected — stricter than JS `=== 2`,
    // deliberately).
    let sprite_version = match version_value {
        None => SpriteVersion::V1,
        Some(serde_json::Value::Number(number)) if number.as_u64() == Some(2) => SpriteVersion::V2,
        Some(_) => return Err(PetJsonError::InvalidSpriteVersion),
    };

    Ok((
        PetMetadata {
            id: raw.id,
            display_name: raw.display_name.trim().to_owned(),
            description: raw.description.trim().to_owned(),
            spritesheet_path,
            sprite_version,
        },
        warnings,
    ))
}

/// Openpets `isSafeCodexPetId`: `^[a-z0-9][a-z0-9_-]{0,63}$` (the literal
/// `builtin` exclusion is applied separately as [`PetJsonError::ReservedId`]).
fn is_valid_pet_id(id: &str) -> bool {
    let mut chars = id.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return false;
    }
    let rest_ok =
        chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    rest_ok && id.chars().count() <= 64
}

fn collect_warnings(value: &serde_json::Value) -> Vec<String> {
    let Some(map) = value.as_object() else {
        return Vec::new();
    };
    map.keys()
        .filter(|key| !KNOWN_KEYS.contains(&key.as_str()))
        .map(|key| {
            if IGNORED_KEYS.contains(&key.as_str()) {
                format!("pet.json ignores known-but-unsupported field `{key}`")
            } else {
                format!("pet.json ignores unknown field `{key}`")
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(json: &str) -> Result<(PetMetadata, Vec<String>), PetJsonError> {
        parse_pet_json(json.as_bytes())
    }

    #[test]
    fn pet_id_regex() {
        assert!(is_valid_pet_id("a"));
        assert!(is_valid_pet_id("hoodie-cat"));
        assert!(is_valid_pet_id("pet_02"));
        assert!(is_valid_pet_id("9lives"));
        assert!(is_valid_pet_id(&"x".repeat(64)));
        // Rejects: empty, wrong first char, invalid chars, too long, unicode.
        assert!(!is_valid_pet_id(""));
        assert!(!is_valid_pet_id("-cat"));
        assert!(!is_valid_pet_id("_cat"));
        assert!(!is_valid_pet_id("Cat"));
        assert!(!is_valid_pet_id("ca t"));
        assert!(!is_valid_pet_id("cat!"));
        assert!(!is_valid_pet_id("catalog.json"));
        assert!(!is_valid_pet_id("café"));
        assert!(!is_valid_pet_id(&"x".repeat(65)));
        // "builtin" matches the regex but is reserved (checked separately).
        assert!(is_valid_pet_id("builtin"));
    }

    #[test]
    fn minimal_valid_v1() {
        let (meta, warnings) = parse(
            r#"{
                "id": "hoodie-cat",
                "displayName": "Hoodie Cat",
                "description": "A cat in a hoodie.",
                "spritesheetPath": "spritesheet.webp"
            }"#,
        )
        .unwrap();
        assert!(warnings.is_empty());
        assert_eq!(meta.id, "hoodie-cat");
        assert_eq!(meta.display_name, "Hoodie Cat");
        assert_eq!(meta.description, "A cat in a hoodie.");
        assert_eq!(meta.spritesheet_path, SpritesheetPath::Webp);
        assert_eq!(meta.sprite_version, SpriteVersion::V1);
        assert_eq!(
            (meta.layout().width(), meta.layout().height()),
            (1536, 1872)
        );
    }

    #[test]
    fn display_name_and_description_are_trimmed() {
        let (meta, _) = parse(
            r#"{
                "id": "cat",
                "displayName": "  Padded Name  ",
                "description": "  padded  ",
                "spritesheetPath": "spritesheet.svg"
            }"#,
        )
        .unwrap();
        assert_eq!(meta.display_name, "Padded Name");
        assert_eq!(meta.description, "padded");
    }

    #[test]
    fn empty_description_is_allowed() {
        // fastpets relaxes openpets' non-empty description rule (0-500 chars).
        let (meta, _) = parse(
            r#"{
                "id": "cat",
                "displayName": "Cat",
                "description": "",
                "spritesheetPath": "spritesheet.webp"
            }"#,
        )
        .unwrap();
        assert_eq!(meta.description, "");
    }

    #[test]
    fn ignored_and_unknown_keys_warn_but_load() {
        let (meta, warnings) = parse(
            r#"{
                "id": "cat",
                "displayName": "Cat",
                "description": "",
                "spritesheetPath": "spritesheet.webp",
                "gazeAnchor": { "x": 0.5, "y": 0.4 },
                "wardrobe": { "outfits": [], "schedule": [] },
                "activities": [],
                "category": "cats",
                "subcategory": "hoodie",
                "sourceUrl": "https://example.com",
                "xHandle": "example",
                "studioSecret": true
            }"#,
        )
        .unwrap();
        assert_eq!(meta.id, "cat");
        assert_eq!(warnings.len(), 8, "7 known-ignored + 1 unknown");
        assert!(warnings.iter().any(|w| w.contains("`gazeAnchor`")));
        assert!(warnings.iter().any(|w| w.contains("`studioSecret`")));
        assert!(warnings.iter().all(|w| w.starts_with("pet.json ignores")));
    }

    #[test]
    fn rejections() {
        let good = r#"
            "displayName": "Cat",
            "description": "",
            "spritesheetPath": "spritesheet.webp""#;
        // id rules.
        assert!(parse(&format!("{{\"id\": \"Cat\", {good}}}")).is_err());
        assert!(parse(&format!("{{\"id\": \"builtin\", {good}}}")).is_err());
        assert!(parse(&format!("{{\"id\": \"-x\", {good}}}")).is_err());
        assert!(parse(&format!("{{\"id\": \"{}\", {good}}}", "x".repeat(65))).is_err());
        // displayName rules.
        assert!(parse(
            "{ \"id\": \"cat\", \"displayName\": \"   \", \"description\": \"\", \"spritesheetPath\": \"spritesheet.webp\" }"
        )
        .is_err());
        assert!(parse(&format!(
            "{{\"id\": \"cat\", \"displayName\": \"{}\", \"description\": \"\", \"spritesheetPath\": \"spritesheet.webp\"}}",
            "x".repeat(81)
        ))
        .is_err());
        // description rule.
        assert!(parse(&format!(
            "{{\"id\": \"cat\", \"displayName\": \"Cat\", \"description\": \"{}\", \"spritesheetPath\": \"spritesheet.webp\"}}",
            "x".repeat(501)
        ))
        .is_err());
        // spritesheetPath rule.
        assert!(parse(
            "{ \"id\": \"cat\", \"displayName\": \"Cat\", \"description\": \"\", \"spritesheetPath\": \"spritesheet.png\" }"
        )
        .is_err());
        assert!(parse(
            "{ \"id\": \"cat\", \"displayName\": \"Cat\", \"description\": \"\", \"spritesheetPath\": \"cat.webp\" }"
        )
        .is_err());
        // spriteVersionNumber rule: absent ok (V1), 2 ok (V2), anything else
        // rejected — including floats and strings.
        assert!(
            parse(&format!(
                "{{\"id\": \"cat\", {good}, \"spriteVersionNumber\": 2}}"
            ))
            .is_ok()
        );
        for bad in ["1", "3", "2.5", "\"2\"", "null"] {
            assert!(
                parse(&format!(
                    "{{\"id\": \"cat\", {good}, \"spriteVersionNumber\": {bad}}}"
                ))
                .is_err(),
                "spriteVersionNumber {bad} must be rejected"
            );
        }
    }

    #[test]
    fn malformed_documents_rejected() {
        assert!(parse("not json at all").is_err());
        assert!(parse("[1, 2, 3]").is_err());
        assert!(parse("\"just a string\"").is_err());
        assert!(parse("{}").is_err(), "missing required fields");
        assert!(parse(
            "{ \"id\": \"cat\", \"displayName\": \"Cat\", \"spritesheetPath\": \"spritesheet.webp\" }"
        )
        .is_err(), "missing description");
        assert!(parse(
            "{ \"id\": 7, \"displayName\": \"Cat\", \"description\": \"\", \"spritesheetPath\": \"spritesheet.webp\" }"
        )
        .is_err(), "wrong scalar type");
    }

    #[test]
    fn oversized_document_rejected() {
        // Pad a valid document past 128 KiB with whitespace inside a string
        // so it stays valid JSON until the size check rejects it.
        let mut json =
            String::from("{ \"id\": \"cat\", \"displayName\": \"Cat\", \"description\": \"");
        json.push_str(&"x".repeat(MAX_PET_JSON_BYTES));
        json.push_str("\", \"spritesheetPath\": \"spritesheet.webp\" }");
        assert!(matches!(parse(&json), Err(PetJsonError::TooLarge)));
    }

    #[test]
    fn spritesheet_path_strings() {
        assert_eq!(
            "spritesheet.webp".parse::<SpritesheetPath>().ok(),
            Some(SpritesheetPath::Webp)
        );
        assert_eq!(
            "spritesheet.svg".parse::<SpritesheetPath>().ok(),
            Some(SpritesheetPath::Svg)
        );
        assert_eq!(SpritesheetPath::Webp.to_string(), "spritesheet.webp");
        assert!("spritesheet.png".parse::<SpritesheetPath>().is_err());
    }
}
