//! Spritesheet decoding to RGBA with exact-dimension and transparency
//! checks.
//!
//! - **WebP**: decoded with the `image` crate. The decoded size must equal
//!   the exact expected size for the declared version (1536×1872 / 1536×2288)
//!   and the image must have an alpha channel with at least one pixel below
//!   full opacity — a pet without actual transparency is broken on any
//!   transparent window, so this applies to V1 as well (openpets only
//!   requires it for V2). Single-image only: animated WebP is rejected by
//!   the decoder itself and the error is mapped.
//! - **SVG**: validated (explicit `width`/`height` + exact
//!   `viewBox="0 0 1536 1872|2288"`) **before** rendering, then rasterized
//!   with `resvg` at the intrinsic size.
//!
//! Relaxation vs openpets (documented deliberately): openpets' installer
//! validates a strict static-SVG element profile (no scripts, CSS, text,
//! filters, `<use>`, rasters, …). fastpets does not port that profile;
//! under `usvg`/`resvg` scripts and event handlers simply do not execute
//! and unsupported content renders as best it can. Only the structural
//! dimension contract above is enforced.

use image::RgbaImage;

use crate::layout::{AtlasLayout, SpriteVersion};
use crate::metadata::SpritesheetPath;

/// Hard cap on any spritesheet file (openpets `maxCodexSpritesheetBytes`).
pub const MAX_SPRITESHEET_BYTES: usize = 100 * 1024 * 1024;
/// Stricter cap for SVG atlases (openpets `maxSvgSpritesheetBytes`).
pub const MAX_SVG_SPRITESHEET_BYTES: usize = 8 * 1024 * 1024;

/// A spritesheet decode/validation failure.
#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    /// File exceeds [`MAX_SPRITESHEET_BYTES`].
    #[error("spritesheet is {0} bytes, exceeding the 100 MiB limit")]
    TooLarge(usize),
    /// SVG file exceeds [`MAX_SVG_SPRITESHEET_BYTES`].
    #[error("SVG spritesheet is {0} bytes, exceeding the 8 MiB limit")]
    SvgTooLarge(usize),
    /// Not a decodable single-image WebP (includes animated WebP and any
    /// non-WebP bytes, since the format is forced).
    #[error("spritesheet is not a decodable single-image WebP: {0}")]
    Webp(#[from] image::ImageError),
    /// Decoded dimensions do not match the declared layout.
    #[error(
        "spritesheet is {actual_w}x{actual_h} px, but the V{version_number} layout \
         requires exactly {expected_w}x{expected_h}"
    )]
    WrongDimensions {
        /// Layout that was requested (V1 = 1, V2 = 2).
        version_number: u8,
        /// Expected width in px.
        expected_w: u32,
        /// Expected height in px.
        expected_h: u32,
        /// Actual decoded width in px.
        actual_w: u32,
        /// Actual decoded height in px.
        actual_h: u32,
    },
    /// The image has no alpha channel at all.
    #[error("spritesheet has no alpha channel")]
    NoAlphaChannel,
    /// The image has an alpha channel but is fully opaque.
    #[error("spritesheet is fully opaque; pets need transparent pixels")]
    NoTransparency,
    /// SVG-specific validation failure (structure, dimensions, rendering).
    #[error("invalid SVG spritesheet: {0}")]
    Svg(String),
}

const SVG_NAMESPACE: &str = "http://www.w3.org/2000/svg";

/// Decode a spritesheet to RGBA, enforcing the exact atlas contract for
/// `layout`.
pub fn decode_atlas(
    bytes: &[u8],
    path: SpritesheetPath,
    layout: AtlasLayout,
) -> Result<RgbaImage, DecodeError> {
    if bytes.len() > MAX_SPRITESHEET_BYTES {
        return Err(DecodeError::TooLarge(bytes.len()));
    }
    match path {
        SpritesheetPath::Webp => decode_webp(bytes, layout),
        SpritesheetPath::Svg => decode_svg(bytes, layout),
    }
}

fn decode_webp(bytes: &[u8], layout: AtlasLayout) -> Result<RgbaImage, DecodeError> {
    // Forcing the format also rejects files whose magic bytes are not WebP
    // (e.g. a renamed PNG); the plain decoder below rejects animated WebP.
    let image = image::load_from_memory_with_format(bytes, image::ImageFormat::WebP)?;
    check_dimensions(layout, image.width(), image.height())?;
    if !image.color().has_alpha() {
        return Err(DecodeError::NoAlphaChannel);
    }
    let rgba = image.to_rgba8();
    require_transparency(&rgba)?;
    Ok(rgba)
}

fn decode_svg(bytes: &[u8], layout: AtlasLayout) -> Result<RgbaImage, DecodeError> {
    if bytes.len() > MAX_SVG_SPRITESHEET_BYTES {
        return Err(DecodeError::SvgTooLarge(bytes.len()));
    }
    let text =
        std::str::from_utf8(bytes).map_err(|_| DecodeError::Svg("not valid UTF-8".to_owned()))?;
    validate_svg_dimensions(text, layout)?;

    // Full parse; any structural XML/SVG error aborts here.
    let options = usvg::Options::default();
    let tree = usvg::Tree::from_str(text, &options)
        .map_err(|err| DecodeError::Svg(format!("parse failed: {err}")))?;
    check_dimensions(
        layout,
        tree.size().width() as u32,
        tree.size().height() as u32,
    )
    .map_err(|_| DecodeError::Svg("usvg size disagrees with declared dimensions".to_owned()))?;

    // Render at the intrinsic size (identity transform): the validated
    // width/height attributes make the tree size exact.
    let Some(mut pixmap) = tiny_skia::Pixmap::new(layout.width(), layout.height()) else {
        return Err(DecodeError::Svg("cannot allocate render buffer".to_owned()));
    };
    resvg::render(
        &tree,
        tiny_skia::Transform::identity(),
        &mut pixmap.as_mut(),
    );
    // resvg produces premultiplied RGBA; demultiply into straight alpha.
    let Some(rgba) =
        RgbaImage::from_raw(layout.width(), layout.height(), pixmap.take_demultiplied())
    else {
        return Err(DecodeError::Svg("render buffer size mismatch".to_owned()));
    };
    require_transparency(&rgba)?;
    Ok(rgba)
}

fn check_dimensions(layout: AtlasLayout, actual_w: u32, actual_h: u32) -> Result<(), DecodeError> {
    let (expected_w, expected_h) = (layout.width(), layout.height());
    if (actual_w, actual_h) != (expected_w, expected_h) {
        return Err(DecodeError::WrongDimensions {
            version_number: match layout.version {
                SpriteVersion::V1 => 1,
                SpriteVersion::V2 => 2,
            },
            expected_w,
            expected_h,
            actual_w,
            actual_h,
        });
    }
    Ok(())
}

fn require_transparency(rgba: &RgbaImage) -> Result<(), DecodeError> {
    if rgba.pixels().any(|pixel| pixel.0[3] != 255) {
        Ok(())
    } else {
        Err(DecodeError::NoTransparency)
    }
}

/// Structural pre-render validation: the root must be an SVG-namespaced
/// `<svg>` with explicit `width`/`height` and an exact matching `viewBox`.
fn validate_svg_dimensions(text: &str, layout: AtlasLayout) -> Result<(), DecodeError> {
    let document = usvg::roxmltree::Document::parse(text)
        .map_err(|err| DecodeError::Svg(format!("invalid XML: {err}")))?;
    let root = document.root_element();
    if root.tag_name().namespace() != Some(SVG_NAMESPACE) || root.tag_name().name() != "svg" {
        return Err(DecodeError::Svg(
            "root element must be <svg> in the SVG namespace".to_owned(),
        ));
    }
    let expected = (layout.width(), layout.height());
    let width = parse_svg_dimension(root.attribute("width"));
    let height = parse_svg_dimension(root.attribute("height"));
    if width != Some(expected.0 as f32) || height != Some(expected.1 as f32) {
        return Err(DecodeError::Svg(format!(
            "explicit width=\"{}\" and height=\"{}\" are required (percentages \
             and other units are not accepted)",
            expected.0, expected.1
        )));
    }
    match parse_view_box(root.attribute("viewBox")) {
        Some((0.0, 0.0, view_w, view_h)) if (view_w as u32, view_h as u32) == expected => Ok(()),
        _ => Err(DecodeError::Svg(format!(
            "viewBox must be exactly \"0 0 {} {}\"",
            expected.0, expected.1
        ))),
    }
}

/// Port of openpets `parseDimension`: `^\d+(\.\d+)?(px)?$` → pixels.
/// Percentages (`100%`), physical units (`10cm`), and exponents are rejected.
fn parse_svg_dimension(value: Option<&str>) -> Option<f32> {
    let value = value?;
    let value = value.strip_suffix("px").unwrap_or(value);
    let bytes = value.as_bytes();
    let mut index = 0;
    let mut int_digits = 0;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
        int_digits += 1;
    }
    if int_digits == 0 {
        return None;
    }
    if index < bytes.len() && bytes[index] == b'.' {
        index += 1;
        let mut frac_digits = 0;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
            frac_digits += 1;
        }
        if frac_digits == 0 {
            return None; // trailing dot like "1536."
        }
    }
    if index != bytes.len() {
        return None; // leftover characters (unit, exponent, sign, ...)
    }
    value.parse::<f32>().ok()
}

/// Parse a `viewBox` attribute into four finite numbers (openpets splits on
/// `[\s,]+` and compares the normalized list).
fn parse_view_box(value: Option<&str>) -> Option<(f32, f32, f32, f32)> {
    let value = value?;
    let mut numbers = [0.0f32; 4];
    let mut count = 0;
    for token in value.split(|c: char| c.is_whitespace() || c == ',') {
        if token.is_empty() {
            continue;
        }
        let number = token.parse::<f32>().ok()?;
        if !number.is_finite() || count == 4 {
            return None;
        }
        numbers[count] = number;
        count += 1;
    }
    if count != 4 {
        return None;
    }
    Some((numbers[0], numbers[1], numbers[2], numbers[3]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svg_dimension_parser_matches_openpets_regex() {
        assert_eq!(parse_svg_dimension(Some("1536")), Some(1536.0));
        assert_eq!(parse_svg_dimension(Some("1536px")), Some(1536.0));
        assert_eq!(parse_svg_dimension(Some("1536.0")), Some(1536.0));
        assert_eq!(parse_svg_dimension(Some("1536.5")), Some(1536.5));
        assert_eq!(parse_svg_dimension(None), None);
        assert_eq!(parse_svg_dimension(Some("")), None);
        assert_eq!(parse_svg_dimension(Some("100%"),), None);
        assert_eq!(parse_svg_dimension(Some("10cm")), None);
        assert_eq!(parse_svg_dimension(Some("1536.")), None);
        assert_eq!(parse_svg_dimension(Some(".5")), None);
        assert_eq!(parse_svg_dimension(Some("-1536")), None);
        assert_eq!(parse_svg_dimension(Some("15e2")), None);
        assert_eq!(parse_svg_dimension(Some(" 1536")), None);
    }

    #[test]
    fn view_box_parser() {
        assert_eq!(
            parse_view_box(Some("0 0 1536 1872")),
            Some((0.0, 0.0, 1536.0, 1872.0))
        );
        // Commas and extra whitespace normalize like openpets.
        assert_eq!(
            parse_view_box(Some("0,0,1536,2288")),
            Some((0.0, 0.0, 1536.0, 2288.0))
        );
        assert_eq!(
            parse_view_box(Some("  0   0  1536  1872 ")),
            Some((0.0, 0.0, 1536.0, 1872.0))
        );
        assert_eq!(parse_view_box(Some("0 0 1536")), None);
        assert_eq!(parse_view_box(Some("0 0 1536 1872 9")), None);
        assert_eq!(parse_view_box(Some("0 0 1536 inf")), None);
        assert_eq!(parse_view_box(Some("0 0 1536 NaN")), None);
        assert_eq!(parse_view_box(None), None);
    }

    #[test]
    fn svg_structural_validation() {
        let good = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"1536\" \
                    height=\"1872\" viewBox=\"0 0 1536 1872\"/>";
        assert!(validate_svg_dimensions(good, AtlasLayout::v1()).is_ok());

        let wrong_view_box = "<svg xmlns=\"http://www.w3.org/2000/svg\" \
             width=\"1536\" height=\"1872\" viewBox=\"0 0 1000 1872\"/>";
        let err = validate_svg_dimensions(wrong_view_box, AtlasLayout::v1()).unwrap_err();
        assert!(err.to_string().contains("viewBox"), "{err}");

        let v2_dimensions_v1_layout = "<svg xmlns=\"http://www.w3.org/2000/svg\" \
             width=\"1536\" height=\"2288\" viewBox=\"0 0 1536 2288\"/>";
        assert!(validate_svg_dimensions(v2_dimensions_v1_layout, AtlasLayout::v1()).is_err());

        // No explicit width/height (viewBox alone is not enough).
        let no_dims = "<svg xmlns=\"http://www.w3.org/2000/svg\" \
             viewBox=\"0 0 1536 1872\"/>";
        let err = validate_svg_dimensions(no_dims, AtlasLayout::v1()).unwrap_err();
        assert!(err.to_string().contains("width"), "{err}");

        // Non-SVG root or wrong namespace.
        let not_svg = "<html><body></body></html>";
        assert!(validate_svg_dimensions(not_svg, AtlasLayout::v1()).is_err());
        let unnamespaced = "<svg width=\"1536\" height=\"1872\" viewBox=\"0 0 1536 1872\"/>";
        assert!(validate_svg_dimensions(unnamespaced, AtlasLayout::v1()).is_err());

        // Broken XML.
        assert!(validate_svg_dimensions("<svg>", AtlasLayout::v1()).is_err());
    }

    #[test]
    fn size_caps_are_checked_before_decoding() {
        // Both caps are pure length checks; exercise them without a real
        // oversized payload (the vec is zeroed, so it never reaches a codec).
        let oversized = vec![0u8; MAX_SPRITESHEET_BYTES + 1];
        assert!(matches!(
            decode_atlas(&oversized, SpritesheetPath::Webp, AtlasLayout::v1()),
            Err(DecodeError::TooLarge(_))
        ));
        let oversized_svg = vec![b' '; MAX_SVG_SPRITESHEET_BYTES + 1];
        assert!(matches!(
            decode_atlas(&oversized_svg, SpritesheetPath::Svg, AtlasLayout::v1()),
            Err(DecodeError::SvgTooLarge(_))
        ));
        // Exactly at the cap passes the check (and fails later as garbage).
        assert!(matches!(
            decode_atlas(
                &oversized_svg[..MAX_SVG_SPRITESHEET_BYTES],
                SpritesheetPath::Svg,
                AtlasLayout::v1()
            ),
            Err(DecodeError::Svg(_))
        ));
    }
}
