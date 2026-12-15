//! Ink metrics: where a pet's visible ink actually sits inside its
//! 192×208 atlas cell, per sprite state.
//!
//! Pet art can lean sideways or leave headroom inside its cell, so
//! centering overlays on the CELL (midline 96, top 0) can float a pill
//! beside the pet or over empty space. [`InkMetrics`] measures, per
//! sprite state and in CELL-LOCAL pixels (x within the 192-px cell, y
//! within the 208-px cell):
//!
//! - **center_x** — the alpha-weighted centroid of the state's ink. The
//!   mass of a pixel is its alpha byte (0..255: transparent weighs 0,
//!   partial alpha weighs proportionally). The alpha maps of the state's
//!   ANIMATED columns — cols `0..sprite_state_def(state).frames` of the
//!   state's row — are SUMMED into one map and a single centroid is
//!   taken from it, so heavier frames weigh more and extra columns the
//!   animation never shows (e.g. V2's neutral pose at row 0 col 6)
//!   cannot skew idle. A row with zero total mass falls back to 96.0
//!   (the cell midline).
//! - **top_y** — the HIGHEST (minimum) first-ink row across the state's
//!   animated frames. A row "has ink" when any pixel in it has alpha >
//!   16 (ignores stray near-invisible pixels). Taking the MIN over
//!   frames guarantees that no animated frame's ink can ever collide
//!   with a pill placed below `top_y - gap`. A fully empty row falls
//!   back to 0.0 (the cell top — the pre-ink-metrics placement).
//!
//! Directional states (8 frames each) are computed for completeness
//! even though fastpets never selects them (no roaming).
//!
//! Build once at startup with [`InkMetrics::compute`] from the decoded
//! atlas; [`InkMetrics::geometric`] reproduces the old cell-geometry
//! behavior (center 96, top 0) for tests and fallbacks.

use crate::layout::{AtlasLayout, FRAME_HEIGHT, FRAME_WIDTH};
use crate::sprite_state::{ALL_SPRITE_STATES, SpriteState, sprite_state_def};

/// A pixel row "has ink" when any of its pixels' alpha exceeds this
/// (ignores stray near-invisible pixels when finding the top edge).
const INK_ALPHA_THRESHOLD: u8 = 16;

/// The geometric fallback centroid: the 192-px cell's midline.
const CELL_CENTER_X: f32 = 96.0;

/// One storage slot per sprite state (ALL_SPRITE_STATES order).
const STATE_COUNT: usize = ALL_SPRITE_STATES.len();

/// Per-sprite-state ink metrics, in CELL-LOCAL pixels
/// (x within the 192-px cell, y within the 208-px cell).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InkMetrics {
    center_x: [f32; STATE_COUNT],
    top_y: [f32; STATE_COUNT],
}

/// The ink metrics for a single [`SpriteState`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InkMetric {
    /// Alpha-weighted centroid of the state's animated ink, cell-local x.
    pub center_x: f32,
    /// Highest (minimum) first-ink row over the state's animated frames,
    /// cell-local y.
    pub top_y: f32,
}

impl InkMetrics {
    /// Alpha-weighted centroid + top ink row, over each state's ANIMATED
    /// columns only (cols `0..sprite_state_def(state).frames` of the
    /// state's row — extra columns like V2's neutral pose at row 0 col 6
    /// must NOT skew idle).
    ///
    /// The atlas must match `layout` pixel-for-pixel (as [`crate::decode_atlas`]
    /// guarantees); a mismatch trips a debug assertion or an out-of-bounds
    /// panic.
    pub fn compute(atlas: &image::RgbaImage, layout: AtlasLayout) -> Self {
        debug_assert_eq!(
            (atlas.width(), atlas.height()),
            (layout.width(), layout.height()),
            "atlas pixel size must match the declared layout"
        );
        let mut metrics = Self {
            center_x: [CELL_CENTER_X; STATE_COUNT],
            top_y: [0.0; STATE_COUNT],
        };
        for state in ALL_SPRITE_STATES {
            let def = sprite_state_def(state);
            let (center_x, top_y) = state_ink(atlas, def.row, def.frames);
            let slot = slot(state);
            metrics.center_x[slot] = center_x;
            metrics.top_y[slot] = top_y;
        }
        metrics
    }

    /// Today's geometric behavior: center 96 (cell midline), top 0 (cell
    /// top) for every state — for tests/fallback.
    pub fn geometric() -> Self {
        Self {
            center_x: [CELL_CENTER_X; STATE_COUNT],
            top_y: [0.0; STATE_COUNT],
        }
    }

    /// The metrics for one sprite state.
    pub fn for_state(&self, state: SpriteState) -> InkMetric {
        let slot = slot(state);
        InkMetric {
            center_x: self.center_x[slot],
            top_y: self.top_y[slot],
        }
    }
}

/// Storage index for a state, in [`ALL_SPRITE_STATES`] order.
///
/// Exhaustive match on purpose: `SpriteState` carries no explicit
/// discriminants, so `as usize` indexing would silently break if the
/// variants were ever reordered — this match (plus the order-pinning
/// test below) fails to compile instead.
fn slot(state: SpriteState) -> usize {
    match state {
        SpriteState::Idle => 0,
        SpriteState::RunningRight => 1,
        SpriteState::RunningLeft => 2,
        SpriteState::Waving => 3,
        SpriteState::Jumping => 4,
        SpriteState::Failed => 5,
        SpriteState::Waiting => 6,
        SpriteState::Running => 7,
        SpriteState::Review => 8,
    }
}

/// `(center_x, top_y)` for one atlas row's first `frames` columns
/// (the row's animated frames), cell-local — see the module doc for the
/// exact semantics.
fn state_ink(atlas: &image::RgbaImage, row: u32, frames: u32) -> (f32, f32) {
    let y_base = row * FRAME_HEIGHT;
    let mut total_mass: u64 = 0; // Σ alpha over the animated frames
    let mut moment: u64 = 0; // Σ (x · alpha) over the animated frames
    let mut top_y: u32 = u32::MAX;
    for frame in 0..frames {
        let x_base = frame * FRAME_WIDTH;
        for cy in 0..FRAME_HEIGHT {
            for cx in 0..FRAME_WIDTH {
                let alpha = atlas.get_pixel(x_base + cx, y_base + cy).0[3];
                if alpha > INK_ALPHA_THRESHOLD && cy < top_y {
                    top_y = cy;
                }
                let mass = u64::from(alpha);
                total_mass += mass;
                moment += mass * u64::from(cx);
            }
        }
    }
    let center_x = if total_mass == 0 {
        CELL_CENTER_X
    } else {
        moment as f32 / total_mass as f32
    };
    // No ink anywhere in the row → the cell top (the fallback placement).
    let top = if top_y == u32::MAX { 0.0 } else { top_y as f32 };
    (center_x, top)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sprite_state::SpriteState;

    /// A blank V2 atlas (1536×2288, fully transparent).
    fn blank_atlas() -> image::RgbaImage {
        image::RgbaImage::new(AtlasLayout::v2().width(), AtlasLayout::v2().height())
    }

    /// Fill a block at cell-local `rect = (x0, y0, x1, y1)` inside cell
    /// `(row, col)` with uniform alpha.
    fn block(
        atlas: &mut image::RgbaImage,
        (row, col): (u32, u32),
        (x0, y0, x1, y1): (u32, u32, u32, u32),
        alpha: u8,
    ) {
        for y in y0..y1 {
            for x in x0..x1 {
                atlas.put_pixel(
                    col * FRAME_WIDTH + x,
                    row * FRAME_HEIGHT + y,
                    image::Rgba([255, 0, 0, alpha]),
                );
            }
        }
    }

    fn compute(atlas: &image::RgbaImage) -> InkMetrics {
        InkMetrics::compute(atlas, AtlasLayout::v2())
    }

    #[test]
    fn slot_order_matches_all_sprite_states() {
        for (index, state) in ALL_SPRITE_STATES.iter().enumerate() {
            assert_eq!(
                slot(*state),
                index,
                "slot must follow ALL_SPRITE_STATES order"
            );
        }
    }

    #[test]
    fn geometric_is_cell_geometry_for_every_state() {
        let geometric = InkMetrics::geometric();
        for state in ALL_SPRITE_STATES {
            assert_eq!(
                geometric.for_state(state),
                InkMetric {
                    center_x: 96.0,
                    top_y: 0.0
                },
                "geometric fallback for {state}"
            );
        }
    }

    #[test]
    fn symmetric_ink_row_centers_on_the_midline() {
        let mut atlas = blank_atlas();
        // 81-wide block centered in the cell (56..137: the discrete
        // centroid of [56,137) is exactly 96) in every idle frame, ink
        // starting at y = 40.
        for col in 0..6 {
            block(&mut atlas, (0, col), (56, 40, 137, 100), 255);
        }
        let idle = compute(&atlas).for_state(SpriteState::Idle);
        assert!(
            (idle.center_x - 96.0).abs() < 0.5,
            "symmetric ink centers at 96, got {}",
            idle.center_x
        );
        assert_eq!(idle.top_y, 40.0);
    }

    #[test]
    fn left_half_ink_in_every_animated_frame_pulls_center_left() {
        let mut atlas = blank_atlas();
        // Left half of the cell in all 6 idle frames: centroid of [0,96)
        // is 47.5.
        for col in 0..6 {
            block(&mut atlas, (0, col), (0, 50, 96, 150), 255);
        }
        let idle = compute(&atlas).for_state(SpriteState::Idle);
        assert!(
            (idle.center_x - 48.0).abs() <= 2.0,
            "left-half ink centers near 48, got {}",
            idle.center_x
        );
        assert_eq!(idle.top_y, 50.0);
    }

    #[test]
    fn mixed_frame_tops_take_the_minimum() {
        let mut atlas = blank_atlas();
        // Frame 0's ink starts at y = 20, frame 1's at y = 60 (33-wide
        // blocks, discrete centroid 80 + 32/2 = 96).
        block(&mut atlas, (0, 0), (80, 20, 113, 30), 255);
        block(&mut atlas, (0, 1), (80, 60, 113, 70), 255);
        let idle = compute(&atlas).for_state(SpriteState::Idle);
        assert_eq!(
            idle.top_y, 20.0,
            "min over frames keeps every frame collision-free"
        );
        assert!((idle.center_x - 96.0).abs() < 0.5);
    }

    #[test]
    fn fully_transparent_row_falls_back_to_geometry() {
        let mut atlas = blank_atlas();
        // Ink in the waiting row only; the waving row stays empty.
        for col in 0..6 {
            block(&mut atlas, (6, col), (56, 30, 137, 90), 255);
        }
        let metrics = compute(&atlas);
        assert_eq!(
            metrics.for_state(SpriteState::Waving),
            InkMetric {
                center_x: 96.0,
                top_y: 0.0
            },
            "empty row → geometric fallback"
        );
        // …while the inked row reports its own ink.
        assert_eq!(metrics.for_state(SpriteState::Waiting).top_y, 30.0);
    }

    #[test]
    fn extra_columns_beyond_the_frame_count_are_ignored() {
        let mut atlas = blank_atlas();
        // Symmetric ink in idle's animated columns 0–5 …
        for col in 0..6 {
            block(&mut atlas, (0, col), (56, 40, 137, 100), 255);
        }
        // … and a far-left, near-top block in col 6 of row 0 — V2's
        // neutral pose, NOT part of idle's 6-frame animation.
        block(&mut atlas, (0, 6), (0, 5, 10, 60), 255);
        let idle = compute(&atlas).for_state(SpriteState::Idle);
        assert!(
            (idle.center_x - 96.0).abs() < 0.5,
            "idle must not be skewed by col 6, got {}",
            idle.center_x
        );
        assert_eq!(
            idle.top_y, 40.0,
            "col 6's higher ink must not move idle's top"
        );

        // The directional rows DO animate 8 columns, so col 7 counts for
        // them (computed for completeness even though never selected).
        block(&mut atlas, (1, 7), (0, 5, 10, 60), 255);
        let running_right = compute(&atlas).for_state(SpriteState::RunningRight);
        assert_eq!(running_right.top_y, 5.0);
        assert!(running_right.center_x < 10.0);
    }

    #[test]
    fn centroid_is_alpha_weighted() {
        let mut atlas = blank_atlas();
        // Opaque left half [0,96) + half-transparent right half [96,192)
        // in one frame. Balance =
        // (255·96·47.5 + 128·96·143.5) / (255·96 + 128·96)
        // = 2,926,128 / 36,768 ≈ 79.58 — LEFT of the 96 midpoint, one
        // third of the way from the opaque block's centroid to the
        // half-transparent one (the pivot sits closer to the heavier
        // mass).
        block(&mut atlas, (0, 0), (0, 40, 96, 100), 255);
        block(&mut atlas, (0, 0), (96, 40, 192, 100), 128);
        let idle = compute(&atlas).for_state(SpriteState::Idle);
        assert!(
            (idle.center_x - 79.58).abs() < 0.5,
            "alpha-weighted balance at ≈79.58, got {}",
            idle.center_x
        );
        assert!(idle.center_x < 96.0);
    }

    #[test]
    fn real_builtin_atlas_ink_metrics_are_sane() {
        let metadata = crate::builtin_metadata();
        let atlas = crate::decode_atlas(
            crate::BUILTIN_ATLAS_WEBP,
            crate::SpritesheetPath::Webp,
            metadata.layout(),
        )
        .expect("the bundled builtin atlas must decode (embedded at compile time)");
        let metrics = InkMetrics::compute(&atlas, metadata.layout());
        for state in ALL_SPRITE_STATES {
            let ink = metrics.for_state(state);
            println!(
                "{:<15} center_x={:>7.2}  top_y={:>6.2}",
                state.as_str(),
                ink.center_x,
                ink.top_y
            );
        }
        // On the builtin Hoodie Cat both effects are small: near-midline
        // centroids and modest headroom (the QA verdict was a visual
        // perception of the waiting pose, not a geometry bug).
        for state in [
            SpriteState::Idle,
            SpriteState::Waiting,
            SpriteState::Running,
            SpriteState::Review,
        ] {
            let ink = metrics.for_state(state);
            assert!(
                (90.0..=102.0).contains(&ink.center_x),
                "{state}: center_x {} outside 90..=102",
                ink.center_x
            );
            assert!(
                (0.0..=60.0).contains(&ink.top_y),
                "{state}: top_y {} outside 0..=60",
                ink.top_y
            );
        }
    }
}
