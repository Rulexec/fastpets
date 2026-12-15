// Cell ink-centering analysis (plan-06 diagnosis): where does the cat sit
// inside its 192x208 cell? cargo run -p fastpets-pet --example cell-center
use fastpets_pet::{AtlasLayout, BUILTIN_ATLAS_WEBP, SpritesheetPath, decode_atlas};
fn main() {
    let atlas = decode_atlas(BUILTIN_ATLAS_WEBP, SpritesheetPath::Webp, AtlasLayout::v2()).unwrap();
    for (row, name) in [(0, "idle"), (6, "waiting"), (7, "running"), (8, "review")] {
        for col in 0..6u32 {
            let (mut x0, mut x1, mut any) = (u32::MAX, 0u32, false);
            for y in 0..208 {
                for x in 0..192 {
                    let px = atlas.get_pixel(col * 192 + x, row * 208 + y);
                    if px[3] > 16 {
                        any = true;
                        x0 = x0.min(x);
                        x1 = x1.max(x);
                    }
                }
            }
            if any {
                println!(
                    "{name} col{col}: ink x[{x0}..{x1}] of 192 -> left gap {x0}, right gap {}, center offset {:+.0}",
                    192 - 1 - x1,
                    (x0 as f32 + x1 as f32) / 2.0 - 96.0
                );
            } else {
                println!("{name} col{col}: empty");
            }
        }
    }
}
