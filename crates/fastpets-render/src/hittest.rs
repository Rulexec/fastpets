//! Pixel-accurate hit testing for the pet window (plan 08).
//!
//! The window is a fixed-size transparent rect, but only the pet's
//! visible ink should grab the mouse: transparent corners of the sprite
//! cell, the empty bubble band, and faint drop shadows must let clicks
//! reach the windows behind the pet. This module answers one question —
//! is a window-local logical point over grabbable ink? — and nothing
//! else. It is pure: no windowing, no clocks, no platform types.
//!
//! Ported policy (OpenPets `pet-alpha-hit-test.ts`, MIT — see
//! `THIRD_PARTY_NOTICES.md`): a sprite pixel counts as solid artwork
//! when its alpha is at least [`HIT_ALPHA_THRESHOLD`], sampled over a
//! 3×3 neighborhood ([`HIT_SAMPLE_RADIUS`]) so a 1 px antialiased hole
//! in an outline cannot make a visible pet ungrabbable. The pill and
//! bubble panels count as ink by containment (they are interactive
//! surfaces there too). Out-of-atlas sampling (an index-math bug, not
//! a transparent pixel) **fails open**: the point counts as ink, since
//! a broken hit test must never make the pet ungrabbable.
//!
//! Threshold note: this 64 threshold is deliberately higher than
//! [`crate::view`]'s ink-metrics edge threshold of 16 — here we decide
//! what the USER can grab (faint shadows sit below 64), there we only
//! needed "first row with any visible ink".

use crate::view::{PetLayout, Rect};
use fastpets_pet::{FRAME_HEIGHT, FRAME_WIDTH};

/// Alpha (0..=255) at or above which a sprite pixel counts as solid
/// artwork. Faint drop shadows sit below this (OpenPets
/// `PET_ALPHA_HIT_THRESHOLD`).
pub const HIT_ALPHA_THRESHOLD: u8 = 64;

/// Sampling neighborhood radius in atlas pixels: a 1 px antialiased
/// hole in an outline must not make a visible pet unclickable
/// (OpenPets `PET_ALPHA_SAMPLE_RADIUS`).
pub const HIT_SAMPLE_RADIUS: i32 = 1;

/// The ink-relevant projection of a [`PetLayout`]: everything the hit
/// test needs, `Copy`, zero-alloc — rebuilt from the fresh layout once
/// per repaint and read on every cursor event.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HitLayout {
    /// The sprite destination rect (logical, window-local).
    sprite: Rect,
    /// Current atlas cell (row, col) of the animated sprite.
    cell_row: u32,
    cell_col: u32,
    /// Whether the sprite is mirrored horizontally (config `pet.flip_x`).
    flip_x: bool,
    /// The status pill panel, when shown.
    pill: Option<Rect>,
    /// The say-bubble panel, when shown.
    bubble: Option<Rect>,
}

impl HitLayout {
    /// Project a layout (called once per repaint, after `pet_layout`).
    pub fn of(layout: &PetLayout) -> Self {
        Self {
            sprite: layout.sprite.rect,
            cell_row: layout.sprite.cell_row,
            cell_col: layout.sprite.cell_col,
            flip_x: layout.sprite.flip_x,
            pill: layout.pill.as_ref().map(|pill| pill.rect),
            bubble: layout.bubble.as_ref().map(|bubble| bubble.rect),
        }
    }
}

/// Whether `rect` contains the point (half-open: right/bottom edges
/// excluded, matching the GPU's texel grid).
fn contains(rect: Rect, x: f32, y: f32) -> bool {
    x >= rect.x && x < rect.right() && y >= rect.y && y < rect.bottom()
}

/// Whether the window-local logical point `(x, y)` is over grabbable
/// ink: inside the pill or bubble panel, or over a sufficiently opaque
/// pixel of the CURRENT sprite cell (3×3 neighborhood, alpha ≥
/// [`HIT_ALPHA_THRESHOLD`], `flip_x`-aware mapping). Everything else —
/// including the transparent parts of the sprite cell — is pass-through.
///
/// Fails open (`true`) when the mapped sample lands outside the atlas:
/// that is an index-math bug, not a transparent pixel, and a broken hit
/// test must never make the pet ungrabbable.
pub fn point_is_ink(atlas: &image::RgbaImage, hit: &HitLayout, x: f32, y: f32) -> bool {
    if let Some(pill) = hit.pill
        && contains(pill, x, y)
    {
        return true;
    }
    if let Some(bubble) = hit.bubble
        && contains(bubble, x, y)
    {
        return true;
    }
    if !contains(hit.sprite, x, y) {
        return false;
    }
    // Window-local → cell-local → atlas pixel. Nearest-neighbor like
    // the quad's UV mapping; flip mirrors around the cell midline.
    let u_frac = (x - hit.sprite.x) / hit.sprite.w; // 0..=1 across the cell
    let v_frac = (y - hit.sprite.y) / hit.sprite.h;
    let mut cell_x = u_frac * FRAME_WIDTH as f32;
    if hit.flip_x {
        cell_x = FRAME_WIDTH as f32 - cell_x;
    }
    let cell_y = v_frac * FRAME_HEIGHT as f32;
    let cell_ox = hit.cell_col as i32 * FRAME_WIDTH as i32;
    let cell_oy = hit.cell_row as i32 * FRAME_HEIGHT as i32;
    let px = cell_x as i32; // floor: cursor coords are fractional
    let py = cell_y as i32;
    // 3×3 neighborhood, clamped INTO the cell (the quad never samples
    // across a cell edge, and neither shall the hit test).
    for dy in -HIT_SAMPLE_RADIUS..=HIT_SAMPLE_RADIUS {
        for dx in -HIT_SAMPLE_RADIUS..=HIT_SAMPLE_RADIUS {
            let sx = (px + dx).clamp(0, FRAME_WIDTH as i32 - 1);
            let sy = (py + dy).clamp(0, FRAME_HEIGHT as i32 - 1);
            let ax = cell_ox + sx;
            let ay = cell_oy + sy;
            if !(0..atlas.width() as i32).contains(&ax) || !(0..atlas.height() as i32).contains(&ay)
            {
                return true; // fail open (see doc comment)
            }
            let alpha = atlas.get_pixel(ax as u32, ay as u32).0[3];
            if alpha >= HIT_ALPHA_THRESHOLD {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use fastpets_pet::AtlasLayout;

    /// A fully transparent V2 atlas with one opaque dot planted per
    /// test (the builtin atlas is 1536×2288; a zeroed image of that
    /// size allocates in microseconds).
    fn atlas() -> image::RgbaImage {
        let layout = AtlasLayout::v2();
        image::RgbaImage::new(layout.width(), layout.height())
    }

    /// Default `HitLayout`: scale 1.0 sprite cell (row 1, col 2) at the
    /// bottom-center of a 320×348 window (the plan-06 geometry), no
    /// pill/bubble.
    fn hit() -> HitLayout {
        HitLayout {
            sprite: Rect {
                x: 64.0,
                y: 140.0,
                w: 192.0,
                h: 208.0,
            },
            cell_row: 1,
            cell_col: 2,
            flip_x: false,
            pill: None,
            bubble: None,
        }
    }

    /// Plant an opaque (or semi-transparent) pixel at CELL-local
    /// coordinates inside `hit`'s cell.
    fn plant(atlas: &mut image::RgbaImage, hit: &HitLayout, cx: i32, cy: i32, alpha: u8) {
        let x = hit.cell_col as i32 * 192 + cx;
        let y = hit.cell_row as i32 * 208 + cy;
        atlas.put_pixel(x as u32, y as u32, image::Rgba([255, 0, 0, alpha]));
    }

    /// Window-local point for CELL-local coordinates (the inverse of
    /// `point_is_ink`'s mapping, unflipped).
    fn at_cell(hit: &HitLayout, cx: f32, cy: f32) -> (f32, f32) {
        (
            hit.sprite.x + cx / 192.0 * hit.sprite.w,
            hit.sprite.y + cy / 208.0 * hit.sprite.h,
        )
    }

    #[test]
    fn opaque_body_pixel_is_ink() {
        let mut atlas = atlas();
        let hit = hit();
        plant(&mut atlas, &hit, 96, 100, 255);
        let (x, y) = at_cell(&hit, 96.3, 100.6); // fractional cursor, floors to (96, 100)
        assert!(point_is_ink(&atlas, &hit, x, y));
    }

    #[test]
    fn transparent_cell_corner_is_not_ink() {
        let atlas = atlas(); // fully transparent
        let hit = hit();
        // Well inside the cell but over nothing: a transparent body pixel.
        let (x, y) = at_cell(&hit, 96.0, 100.0);
        assert!(!point_is_ink(&atlas, &hit, x, y));
        // The transparent corner of the window (bubble band).
        assert!(!point_is_ink(&atlas, &hit, 10.0, 10.0));
    }

    #[test]
    fn alpha_threshold_is_at_least_64() {
        let hit = hit();
        let (x, y) = at_cell(&hit, 96.0, 100.0);
        let mut shadow = atlas();
        plant(&mut shadow, &hit, 96, 100, 63);
        assert!(
            !point_is_ink(&shadow, &hit, x, y),
            "alpha 63 is shadow, not ink"
        );
        let mut artwork = atlas();
        plant(&mut artwork, &hit, 96, 100, 64);
        assert!(point_is_ink(&artwork, &hit, x, y), "alpha 64 is artwork");
    }

    #[test]
    fn neighborhood_covers_an_antialiased_hole() {
        // A 3×3 opaque block with its center punched out: the 1 px hole
        // still reads as ink via its neighbors.
        let mut atlas = atlas();
        let hit = hit();
        for dy in -1..=1 {
            for dx in -1..=1 {
                if dx == 0 && dy == 0 {
                    plant(&mut atlas, &hit, 96, 100, 0);
                } else {
                    plant(&mut atlas, &hit, 96 + dx, 100 + dy, 255);
                }
            }
        }
        let (x, y) = at_cell(&hit, 96.0, 100.0);
        assert!(point_is_ink(&atlas, &hit, x, y));
    }

    #[test]
    fn neighborhood_stays_inside_the_cell() {
        // Ink in the NEIGHBORING cell (col 3) must not leak through a
        // cell-edge sample of col 2.
        let mut atlas = atlas();
        let hit = hit(); // cell (1, 2): atlas x ∈ [384, 576)
        let leak_x = hit.cell_col as i32 * 192 + 192; // first px of col 3
        let edge_y = hit.cell_row as i32 * 208 + 5;
        atlas.put_pixel(leak_x as u32, edge_y as u32, image::Rgba([255, 0, 0, 255]));
        let (x, y) = at_cell(&hit, 191.5, 5.0); // last column of cell 2
        assert!(!point_is_ink(&atlas, &hit, x, y));
    }

    #[test]
    fn flip_x_mirrors_the_sampling() {
        // A 3-px ink stripe at cell-local x = 30..32: with flip_x it is
        // grabbable at window x ≈ 160..162 (mirrored), not at 30..32.
        let mut atlas = atlas();
        let mut hit = hit();
        hit.flip_x = true;
        for cx in 30..=32 {
            plant(&mut atlas, &hit, cx, 100, 255);
        }
        let mirrored = at_cell(&hit, 160.5, 100.0); // maps to cell x ≈ 31
        let unmirrored = at_cell(&hit, 31.0, 100.0); // maps to cell x ≈ 161
        assert!(point_is_ink(&atlas, &hit, mirrored.0, mirrored.1));
        assert!(!point_is_ink(&atlas, &hit, unmirrored.0, unmirrored.1));
    }

    #[test]
    fn pill_and_bubble_rects_are_ink() {
        let atlas = atlas();
        let mut hit = hit();
        hit.pill = Some(Rect {
            x: 100.0,
            y: 100.0,
            w: 80.0,
            h: 20.0,
        });
        hit.bubble = Some(Rect {
            x: 40.0,
            y: 20.0,
            w: 240.0,
            h: 60.0,
        });
        assert!(point_is_ink(&atlas, &hit, 140.0, 110.0)); // pill center
        assert!(point_is_ink(&atlas, &hit, 160.0, 50.0)); // bubble center
        // Edges are half-open: the panel's right/bottom edge passes through.
        assert!(!point_is_ink(&atlas, &hit, 180.0, 110.0)); // pill right edge
        assert!(!point_is_ink(&atlas, &hit, 160.0, 20.0 - 0.1)); // above bubble
    }

    #[test]
    fn outside_everything_is_not_ink() {
        let atlas = atlas();
        let hit = hit();
        assert!(!point_is_ink(&atlas, &hit, -1.0, -1.0));
        assert!(!point_is_ink(&atlas, &hit, 319.9, 347.9));
    }

    #[test]
    fn sprite_edges_sample_without_panic() {
        let mut atlas = atlas();
        let hit = hit();
        plant(&mut atlas, &hit, 191, 207, 255); // bottom-right cell pixel
        // Bottom-right corner of the sprite: floors to (191, 207); the
        // neighborhood clamps at the cell edge instead of panicking.
        let (right, bottom) = at_cell(&hit, 191.9, 207.9);
        assert!(point_is_ink(&atlas, &hit, right, bottom));
        // Top-left corner: far from the planted pixel, transparent.
        let (left, top) = at_cell(&hit, 0.0, 0.0);
        assert!(!point_is_ink(&atlas, &hit, left, top));
    }

    #[test]
    fn out_of_atlas_fails_open() {
        // A cell beyond the grid is an index bug: the point must fail
        // OPEN (ink) so the pet stays grabbable, never fall through.
        let atlas = atlas();
        let mut hit = hit();
        hit.cell_col = 8; // V2 grid has 8 columns: 0..=7
        let (x, y) = at_cell(&hit, 96.0, 100.0);
        assert!(point_is_ink(&atlas, &hit, x, y));
        hit.cell_row = 11; // V2 grid has 11 rows: 0..=10
        hit.cell_col = 2;
        assert!(point_is_ink(&atlas, &hit, x, y));
    }

    #[test]
    fn hit_layout_of_projects_the_pet_layout() {
        let layout = PetLayout {
            sprite: crate::view::SpriteDraw {
                rect: Rect {
                    x: 1.0,
                    y: 2.0,
                    w: 192.0,
                    h: 208.0,
                },
                cell_row: 3,
                cell_col: 4,
                uv: crate::view::UvRect::default(),
                flip_x: true,
            },
            pill: Some(crate::view::PillDraw {
                rect: Rect {
                    x: 5.0,
                    y: 6.0,
                    w: 7.0,
                    h: 8.0,
                },
                dot: None,
                label: "Working".to_owned(),
                class: crate::view::PillClass::Busy,
            }),
            bubble: None,
        };
        let hit = HitLayout::of(&layout);
        assert_eq!(hit.sprite, layout.sprite.rect);
        assert_eq!(hit.cell_row, 3);
        assert_eq!(hit.cell_col, 4);
        assert!(hit.flip_x);
        assert_eq!(hit.pill, layout.pill.as_ref().map(|pill| pill.rect));
        assert_eq!(hit.bubble, None);
    }
}
