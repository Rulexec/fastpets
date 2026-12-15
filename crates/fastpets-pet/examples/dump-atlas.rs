//! Decodes the bundled built-in atlas and writes it as a PNG for eyeballing
//! against the source WebP (row 7 should show the run cycle cells).
//!
//! Usage: `cargo run -p fastpets-pet --example dump-atlas [-- <output.png>]`
//! (defaults to `./atlas-dump.png`).

use fastpets_pet::{AtlasLayout, BUILTIN_ATLAS_WEBP, SpritesheetPath, decode_atlas};

fn main() {
    let output = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "atlas-dump.png".to_owned());

    let atlas = decode_atlas(BUILTIN_ATLAS_WEBP, SpritesheetPath::Webp, AtlasLayout::v2())
        .unwrap_or_else(|err| {
            eprintln!("failed to decode the bundled atlas: {err}");
            std::process::exit(1);
        });

    atlas.save(&output).unwrap_or_else(|err| {
        eprintln!("failed to write {output}: {err}");
        std::process::exit(1);
    });
    println!("wrote {output} ({}x{} RGBA)", atlas.width(), atlas.height());
}
