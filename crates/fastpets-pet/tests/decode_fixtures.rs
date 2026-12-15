//! Integration tests: spritesheet decode (bundled WebP atlas, synthetic
//! WebP variants, SVG fixtures).

use std::io::Cursor;

use fastpets_pet::image::{DynamicImage, ImageFormat, RgbaImage};
use fastpets_pet::{
    AtlasLayout, BUILTIN_ATLAS_WEBP, DecodeError, SpriteVersion, SpritesheetPath, builtin_metadata,
    decode_atlas,
};

fn read_fixture(name: &str) -> Vec<u8> {
    let path = format!("tests/fixtures/{name}");
    std::fs::read(&path).unwrap_or_else(|err| panic!("cannot read {path}: {err}"))
}

fn encode_webp(image: DynamicImage) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    image
        .write_to(&mut bytes, ImageFormat::WebP)
        .expect("encode synthetic webp");
    bytes.into_inner()
}

/// 1536×1872 RGBA with a transparent hole: passes every V1 check.
fn synthetic_v1_rgba() -> DynamicImage {
    let mut buffer = RgbaImage::new(1536, 1872);
    for (x, y, pixel) in buffer.enumerate_pixels_mut() {
        *pixel = if x < 192 && y < 208 {
            [51, 102, 204, 255].into() // opaque #3366cc cell
        } else {
            [0, 0, 0, 0].into() // transparent everywhere else
        };
    }
    DynamicImage::ImageRgba8(buffer)
}

#[test]
fn bundled_atlas_decodes_to_exact_v2_with_transparency() {
    let atlas = decode_atlas(BUILTIN_ATLAS_WEBP, SpritesheetPath::Webp, AtlasLayout::v2())
        .expect("bundled Hoodie Cat atlas must decode");
    assert_eq!((atlas.width(), atlas.height()), (1536, 2288));
    assert!(atlas.pixels().any(|p| p.0[3] < 255), "needs transparency");
}

#[test]
fn builtin_metadata_is_hoodie_cat_v2() {
    let meta = builtin_metadata();
    assert_eq!(meta.id, "builtin");
    assert_eq!(meta.display_name, "Hoodie Cat");
    assert_eq!(meta.spritesheet_path, SpritesheetPath::Webp);
    assert_eq!(meta.sprite_version, SpriteVersion::V2);
    assert_eq!(
        (meta.layout().width(), meta.layout().height()),
        (1536, 2288)
    );
}

#[test]
fn synthetic_webp_v1_ok() {
    let bytes = encode_webp(synthetic_v1_rgba());
    let atlas = decode_atlas(&bytes, SpritesheetPath::Webp, AtlasLayout::v1())
        .expect("synthetic V1 webp must decode");
    assert_eq!((atlas.width(), atlas.height()), (1536, 1872));
    assert_eq!(atlas.get_pixel(10, 10).0, [51, 102, 204, 255]);
    assert_eq!(atlas.get_pixel(1000, 1000).0[3], 0);
}

#[test]
fn synthetic_webp_rejects_missing_alpha_channel() {
    // RGB input → WebP without an alpha channel.
    let rgb = DynamicImage::ImageRgb8(fastpets_pet::image::RgbImage::from_pixel(
        1536,
        1872,
        [51, 102, 204].into(),
    ));
    let bytes = encode_webp(rgb);
    match decode_atlas(&bytes, SpritesheetPath::Webp, AtlasLayout::v1()) {
        Err(DecodeError::NoAlphaChannel) => {}
        other => panic!("expected NoAlphaChannel, got {other:?}"),
    }
}

#[test]
fn synthetic_webp_rejects_fully_opaque_alpha() {
    // Alpha channel present but every pixel opaque.
    let mut buffer = RgbaImage::from_pixel(1536, 1872, [51, 102, 204, 255].into());
    buffer.get_pixel_mut(0, 0).0[3] = 0; // one transparent pixel fixes it…
    let opaque = DynamicImage::ImageRgba8(RgbaImage::from_pixel(
        1536,
        1872,
        [51, 102, 204, 255].into(),
    ));
    let bytes = encode_webp(opaque);
    match decode_atlas(&bytes, SpritesheetPath::Webp, AtlasLayout::v1()) {
        Err(DecodeError::NoTransparency) => {}
        other => panic!("expected NoTransparency, got {other:?}"),
    }
    // …and with it the decode succeeds.
    let bytes = encode_webp(DynamicImage::ImageRgba8(buffer));
    assert!(decode_atlas(&bytes, SpritesheetPath::Webp, AtlasLayout::v1()).is_ok());
}

#[test]
fn webp_wrong_dimensions_rejected() {
    let small = DynamicImage::ImageRgba8(RgbaImage::from_pixel(1536, 2288, [0, 0, 0, 0].into()));
    let bytes = encode_webp(small);
    match decode_atlas(&bytes, SpritesheetPath::Webp, AtlasLayout::v1()) {
        // Declared V1 (1872 tall) but the file is 2288 tall.
        Err(DecodeError::WrongDimensions {
            version_number: 1,
            expected_w: 1536,
            expected_h: 1872,
            actual_w: 1536,
            actual_h: 2288,
        }) => {}
        other => panic!("expected WrongDimensions V1, got {other:?}"),
    }
    // Same file declared V2 decodes fine.
    assert!(decode_atlas(&bytes, SpritesheetPath::Webp, AtlasLayout::v2()).is_ok());
}

#[test]
fn webp_format_is_forced() {
    // PNG bytes declared as spritesheet.webp must be rejected outright.
    let mut png = Cursor::new(Vec::new());
    synthetic_v1_rgba()
        .write_to(&mut png, ImageFormat::Png)
        .unwrap();
    let png_bytes = png.into_inner();
    assert!(png_bytes.starts_with(&[0x89, b'P', b'N', b'G']));
    match decode_atlas(&png_bytes, SpritesheetPath::Webp, AtlasLayout::v1()) {
        Err(DecodeError::Webp(_)) => {}
        other => panic!("expected Webp error for PNG bytes, got {other:?}"),
    }
}

#[test]
fn garbage_webp_rejected() {
    match decode_atlas(b"not a webp", SpritesheetPath::Webp, AtlasLayout::v1()) {
        Err(DecodeError::Webp(_)) => {}
        other => panic!("expected Webp error for garbage, got {other:?}"),
    }
}

#[test]
fn svg_fixture_v1_decodes() {
    let bytes = read_fixture("atlas-v1.svg");
    let atlas =
        decode_atlas(&bytes, SpritesheetPath::Svg, AtlasLayout::v1()).expect("V1 SVG atlas");
    assert_eq!((atlas.width(), atlas.height()), (1536, 1872));
    // Spot-check rendered cells against the fixture rects…
    assert_eq!(atlas.get_pixel(10, 10).0, [51, 102, 204, 255]); // #3366cc
    assert_eq!(atlas.get_pixel(300, 50).0, [204, 102, 51, 255]); // #cc6633
    assert_eq!(atlas.get_pixel(10, 1466).0, [51, 51, 51, 255]); // row 7 #333333
    // …and the empty background stays fully transparent after demultiply.
    assert_eq!(atlas.get_pixel(1000, 1000).0, [0, 0, 0, 0]);
}

#[test]
fn svg_wrong_view_box_rejected() {
    let bytes = read_fixture("atlas-wrong-viewbox.svg");
    match decode_atlas(&bytes, SpritesheetPath::Svg, AtlasLayout::v1()) {
        Err(DecodeError::Svg(reason)) => {
            assert!(
                reason.contains("viewBox"),
                "reason should name viewBox: {reason}"
            )
        }
        other => panic!("expected Svg error, got {other:?}"),
    }
}

#[test]
fn svg_missing_dimensions_rejected() {
    let bytes = read_fixture("atlas-no-dimensions.svg");
    match decode_atlas(&bytes, SpritesheetPath::Svg, AtlasLayout::v1()) {
        Err(DecodeError::Svg(reason)) => {
            assert!(
                reason.contains("width"),
                "reason should name width: {reason}"
            )
        }
        other => panic!("expected Svg error, got {other:?}"),
    }
}

#[test]
fn svg_v2_dimensions_accepted() {
    let svg = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"1536\" height=\"2288\" \
               viewBox=\"0 0 1536 2288\"><rect x=\"0\" y=\"0\" width=\"192\" height=\"208\" \
               fill=\"#3366cc\"/></svg>";
    let atlas = decode_atlas(svg.as_bytes(), SpritesheetPath::Svg, AtlasLayout::v2())
        .expect("V2 SVG atlas");
    assert_eq!((atlas.width(), atlas.height()), (1536, 2288));
    // Same SVG declared V1 must fail the dimension check.
    assert!(matches!(
        decode_atlas(svg.as_bytes(), SpritesheetPath::Svg, AtlasLayout::v1()),
        Err(DecodeError::Svg(_))
    ));
}

#[test]
fn svg_garbage_rejected() {
    for garbage in ["not svg at all", "", "\u{fffd}\u{fffd}"] {
        match decode_atlas(garbage.as_bytes(), SpritesheetPath::Svg, AtlasLayout::v1()) {
            Err(DecodeError::Svg(_)) => {}
            other => panic!("expected Svg error for {garbage:?}, got {other:?}"),
        }
    }
    // Invalid UTF-8.
    assert!(matches!(
        decode_atlas(&[0xff, 0xfe, 0xfd], SpritesheetPath::Svg, AtlasLayout::v1()),
        Err(DecodeError::Svg(_))
    ));
}
