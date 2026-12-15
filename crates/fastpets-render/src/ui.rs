//! The UI layer rasterizer: pill + bubble panels (rounded rects, border)
//! and their text, drawn on the CPU into one straight-alpha RGBA scratch
//! the GPU side uploads as a second texture.
//!
//! Re-rasterized ONLY when the layout inputs change (pill label/class,
//! bubble message, device scale) — never per frame; the windowing layer
//! owns that cache. Everything here is physical pixels; the logical
//! layout comes from [`crate::view`].

use crate::text::{TextEngine, blit_glyph, layout_lines_physical};
use crate::view::{
    BUBBLE_BORDER, BUBBLE_FILL, BUBBLE_FONT_PX, BUBBLE_PADDING, BUBBLE_RADIUS, BUBBLE_TEXT,
    Color32, PILL_DOT_DIAMETER, PILL_DOT_GAP, PILL_DOT_RING, PILL_FONT_PX, PILL_PADDING_X,
    PILL_PADDING_Y, PILL_RADIUS, PetLayout,
};

/// A rasterized UI layer ready for texture upload.
pub struct UiRaster {
    /// Straight-alpha RGBA, top-left origin, `w × h × 4` bytes.
    pub rgba: Vec<u8>,
    pub w: u32,
    pub h: u32,
}

/// Rasterize the pill + bubble of `layout` (logical) into a scratch of
/// `window_w × window_h` PHYSICAL pixels at `scale` device factor.
///
/// Draw order within the scratch: bubble panel, bubble text, pill panel,
/// pill text (they never overlap, so the order only matters for the
/// 1 px border blend).
pub fn rasterize_ui(
    engine: &TextEngine,
    layout: &PetLayout,
    window_w_px: u32,
    window_h_px: u32,
    scale: f32,
) -> UiRaster {
    let mut raster = UiRaster {
        rgba: vec![0u8; (window_w_px * window_h_px * 4) as usize],
        w: window_w_px,
        h: window_h_px,
    };

    if let Some(bubble) = &layout.bubble {
        let rect = to_physical(bubble.rect, scale);
        rounded_rect_panel(&mut raster, rect, BUBBLE_RADIUS * scale, BUBBLE_FILL);
        // 1 px logical border, drawn as an inner ring.
        let border_w = scale.max(1.0);
        ring_border(
            &mut raster,
            rect,
            BUBBLE_RADIUS * scale,
            border_w,
            BUBBLE_BORDER,
        );
        let glyphs = layout_lines_physical(
            engine,
            &bubble.lines,
            (bubble.rect.w - 2.0 * BUBBLE_PADDING).max(0.0),
            BUBBLE_FONT_PX,
            scale,
            rect.x + BUBBLE_PADDING * scale,
            rect.y + BUBBLE_PADDING * scale,
        );
        for glyph in &glyphs {
            blit_glyph(
                engine,
                &mut raster.rgba,
                raster.w,
                raster.h,
                glyph,
                BUBBLE_TEXT,
            );
        }
    }

    if let Some(pill) = &layout.pill {
        let rect = to_physical(pill.rect, scale);
        let (bg, text_color) = pill.class.colors();
        rounded_rect_panel(&mut raster, rect, PILL_RADIUS * scale, bg);
        // Plan 12: the unread dot — a ring in the text color of the class
        // (white on the colored pills, dark on the white one), then the
        // dot itself. The ring keeps a red dot visible on the red Oops pill.
        let mut dot_extra = 0.0;
        if let Some(dot) = pill.dot {
            dot_extra = PILL_DOT_DIAMETER + PILL_DOT_GAP;
            let cx = rect.x + rect.w - (PILL_PADDING_X + PILL_DOT_DIAMETER / 2.0) * scale;
            let cy = rect.y + rect.h / 2.0;
            filled_circle(
                &mut raster,
                cx,
                cy,
                (PILL_DOT_DIAMETER / 2.0 + PILL_DOT_RING) * scale,
                text_color,
            );
            filled_circle(&mut raster, cx, cy, PILL_DOT_DIAMETER / 2.0 * scale, dot);
        }
        let glyphs = layout_lines_physical(
            engine,
            std::slice::from_ref(&pill.label),
            (pill.rect.w - 2.0 * PILL_PADDING_X - dot_extra).max(0.0),
            PILL_FONT_PX,
            scale,
            rect.x + PILL_PADDING_X * scale,
            rect.y + PILL_PADDING_Y * scale,
        );
        for glyph in &glyphs {
            blit_glyph(
                engine,
                &mut raster.rgba,
                raster.w,
                raster.h,
                glyph,
                text_color,
            );
        }
    }

    // Debug aid (plan-06 diagnosis): draw a thin magenta border around the
    // exact GPU sprite rect so a human can judge cat-in-rect and
    // pill-over-rect alignment on screen. Env-gated, read once per process.
    if debug_sprite_rect() {
        ring_border(
            &mut raster,
            to_physical(layout.sprite.rect, scale),
            0.0,
            scale.max(1.0),
            Color32([255, 0, 255, 220]),
        );
    }

    raster
}

/// `FASTPETS_DEBUG_SPRITE_RECT=1` — border the sprite rect (read once).
pub(crate) fn debug_sprite_rect() -> bool {
    static FLAG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FLAG.get_or_init(|| {
        std::env::var("FASTPETS_DEBUG_SPRITE_RECT")
            .map(|v| v == "1")
            .unwrap_or(false)
    })
}

/// A physical-pixel rect.
#[derive(Debug, Clone, Copy, PartialEq)]
struct PhysRect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

fn to_physical(rect: crate::view::Rect, scale: f32) -> PhysRect {
    PhysRect {
        x: (rect.x * scale).round(),
        y: (rect.y * scale).round(),
        w: (rect.w * scale).round(),
        h: (rect.h * scale).round(),
    }
}

/// Signed distance from a rounded-rect boundary (negative inside), in
/// physical pixels, for a pixel's center. The classic rounded-box SDF
/// (quilez style): `min(max(qx, qy), 0) + |max(q, 0)| − r` with
/// `q = |p − c| − (half − r)`.
fn rounded_rect_sdf(px: f32, py: f32, rect: PhysRect, radius: f32) -> f32 {
    let half_w = rect.w / 2.0;
    let half_h = rect.h / 2.0;
    // Clamp the radius so a tiny panel still draws fully rounded.
    let radius = radius.min(half_w).min(half_h);
    let cx = rect.x + half_w;
    let cy = rect.y + half_h;
    let qx = (px - cx).abs() - (half_w - radius);
    let qy = (py - cy).abs() - (half_h - radius);
    let outside = qx.max(0.0).hypot(qy.max(0.0));
    let inside = qx.max(qy).min(0.0);
    outside + inside - radius
}

/// Fill a rounded rect (straight alpha, source-over blend).
fn rounded_rect_panel(raster: &mut UiRaster, rect: PhysRect, radius: f32, color: Color32) {
    let (x0, y0) = (
        rect.x.floor().max(0.0) as u32,
        rect.y.floor().max(0.0) as u32,
    );
    let x1 = (rect.x + rect.w).ceil().min(raster.w as f32) as u32;
    let y1 = (rect.y + rect.h).ceil().min(raster.h as f32) as u32;
    for y in y0..y1 {
        for x in x0..x1 {
            let d = rounded_rect_sdf(x as f32 + 0.5, y as f32 + 0.5, rect, radius);
            if d <= 0.5 {
                let alpha = coverage(d);
                if alpha == 0 {
                    continue;
                }
                let di = ((y * raster.w + x) * 4) as usize;
                let [r, g, b, a] = color.0;
                let a = scale_u8(a, alpha);
                crate::text::blend_source_over(&mut raster.rgba, di, r, g, b, a);
            }
        }
    }
}

/// Fill a circle (straight alpha, source-over blend), anti-aliased on
/// the boundary — the unread dot and its ring (plan 12).
fn filled_circle(raster: &mut UiRaster, cx: f32, cy: f32, radius: f32, color: Color32) {
    let x0 = (cx - radius - 1.0).floor().max(0.0) as u32;
    let y0 = (cy - radius - 1.0).floor().max(0.0) as u32;
    let x1 = (cx + radius + 1.0).ceil().min(raster.w as f32) as u32;
    let y1 = (cy + radius + 1.0).ceil().min(raster.h as f32) as u32;
    for y in y0..y1 {
        for x in x0..x1 {
            let dx = x as f32 + 0.5 - cx;
            let dy = y as f32 + 0.5 - cy;
            let d = dx.hypot(dy) - radius;
            if d <= 0.5 {
                let alpha = coverage(d);
                if alpha == 0 {
                    continue;
                }
                let di = ((y * raster.w + x) * 4) as usize;
                let [r, g, b, a] = color.0;
                let a = scale_u8(a, alpha);
                crate::text::blend_source_over(&mut raster.rgba, di, r, g, b, a);
            }
        }
    }
}

/// Draw a `width`-px border ring just inside a rounded rect's boundary,
/// feathered at both edges.
fn ring_border(raster: &mut UiRaster, rect: PhysRect, radius: f32, width: f32, color: Color32) {
    let (x0, y0) = (
        rect.x.floor().max(0.0) as u32,
        rect.y.floor().max(0.0) as u32,
    );
    let x1 = (rect.x + rect.w).ceil().min(raster.w as f32) as u32;
    let y1 = (rect.y + rect.h).ceil().min(raster.h as f32) as u32;
    for y in y0..y1 {
        for x in x0..x1 {
            let d = rounded_rect_sdf(x as f32 + 0.5, y as f32 + 0.5, rect, radius);
            // Ring: `width` px inward from the boundary at d = 0.
            if d < 0.5 && d > -width - 1.0 {
                // Feather at the outer edge (d → 0) and the inner edge
                // (d → −width), whichever is less covered.
                let alpha = coverage(d).min(coverage(-width - d));
                if alpha == 0 {
                    continue;
                }
                let di = ((y * raster.w + x) * 4) as usize;
                let [r, g, b, a] = color.0;
                let a = scale_u8(a, alpha);
                crate::text::blend_source_over(&mut raster.rgba, di, r, g, b, a);
            }
        }
    }
}

/// 0..=255 anti-aliased coverage for a signed distance `d` (boundary at
/// 0, one physical pixel of feather — pixel center convention: `d` is
/// measured to the pixel CENTER, so coverage = 0.5 − d clamped to [0,1]).
fn coverage(d: f32) -> u8 {
    let cov = (0.5 - d).clamp(0.0, 1.0);
    (cov * 255.0).round() as u8
}

fn scale_u8(v: u8, alpha: u8) -> u8 {
    ((u16::from(v) * u16::from(alpha) + 127) / 255) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    fn phys_rect(x: f32, y: f32, w: f32, h: f32) -> PhysRect {
        PhysRect { x, y, w, h }
    }

    #[test]
    fn coverage_is_anti_aliased_and_bounded() {
        assert_eq!(coverage(-10.0), 255);
        assert_eq!(coverage(10.0), 0);
        assert_eq!(coverage(0.0), 128, "boundary ≈ half coverage");
        assert!(coverage(-0.4) > 128 && coverage(-0.4) < 255);
        assert!(coverage(0.4) > 0 && coverage(0.4) < 128);
    }

    #[test]
    fn rounded_rect_fills_interior_and_skips_outside() {
        let mut raster = UiRaster {
            rgba: vec![0; 40 * 40 * 4],
            w: 40,
            h: 40,
        };
        let rect = phys_rect(10.0, 10.0, 20.0, 20.0);
        rounded_rect_panel(&mut raster, rect, 5.0, Color32([255, 0, 0, 255]));
        let px = |x: u32, y: u32| {
            let i = ((y * 40 + x) * 4) as usize;
            (raster.rgba[i], raster.rgba[i + 3])
        };
        // Center: fully opaque red.
        assert_eq!(px(20, 20), (255, 255));
        // Well outside: untouched.
        assert_eq!(px(2, 2), (0, 0));
        // Corner pixel outside the r=5 corner circle (center at (15,15)):
        // (10.5,10.5) is 6.36 away > 5 → cut; one step in is covered.
        assert_eq!(px(10, 10), (0, 0), "rounded corner cuts the corner");
        assert!(px(11, 11).1 > 0, "just inside the corner arc is covered");
        // Roughly the interior: count opaque pixels — a r=5 corner cuts
        // ≈ 4×(25 − π·25/4) ≈ 15 px, so ≈ 385 of 400 are on.
        let opaque = (0..40)
            .flat_map(|y| (0..40).map(move |x| (x, y)))
            .filter(|&(x, y)| px(x, y).1 > 0)
            .count();
        assert!(opaque > 370 && opaque < 400, "opaque count {opaque}");
    }

    #[test]
    fn tiny_panel_clamps_radius_instead_of_inverting() {
        let mut raster = UiRaster {
            rgba: vec![0; 8 * 8 * 4],
            w: 8,
            h: 8,
        };
        // Radius 9 > half-size: must still fill the full 6×4 panel.
        rounded_rect_panel(
            &mut raster,
            phys_rect(1.0, 2.0, 6.0, 4.0),
            9.0,
            Color32::WHITE,
        );
        let opaque = raster.rgba.chunks_exact(4).filter(|p| p[3] > 0).count();
        assert!(opaque >= 20, "small panel mostly filled ({opaque})");
        assert!(opaque <= 24);
    }

    #[test]
    fn filled_circle_fills_the_center_and_nothing_outside() {
        let mut raster = UiRaster {
            rgba: vec![0; 40 * 40 * 4],
            w: 40,
            h: 40,
        };
        filled_circle(&mut raster, 20.0, 20.0, 5.0, Color32([255, 0, 0, 255]));
        // Takes the raster as a parameter: a closure would capture the
        // first buffer and read stale pixels after the shadowing `let`.
        fn px(raster: &UiRaster, x: u32, y: u32) -> (u8, u8) {
            let i = ((y * 40 + x) * 4) as usize;
            (raster.rgba[i], raster.rgba[i + 3])
        }
        // Center: fully opaque red.
        assert_eq!(px(&raster, 20, 20), (255, 255));
        // Well outside: untouched.
        assert_eq!(px(&raster, 20, 30), (0, 0));
        assert_eq!(px(&raster, 2, 2), (0, 0));
        // A ring then a dot (the production construction: ring radius =
        // dot radius + PILL_DOT_RING): the center is the dot color, the
        // ONE pixel outside the dot radius is the ring color, and
        // nothing is drawn beyond it.
        let mut raster = UiRaster {
            rgba: vec![0; 40 * 40 * 4],
            w: 40,
            h: 40,
        };
        filled_circle(&mut raster, 20.0, 20.0, 5.0, Color32([255, 255, 255, 255]));
        filled_circle(&mut raster, 20.0, 20.0, 4.0, Color32([239, 68, 68, 255]));
        assert_eq!(px(&raster, 20, 20), (239, 255), "the dot covers the center");
        let (ring_red, ring_alpha) = px(&raster, 15, 20);
        assert_eq!(ring_red, 255, "the ring shows one pixel outside the dot");
        assert!(
            ring_alpha > 200,
            "the ring pixel is nearly solid ({ring_alpha})"
        );
        assert_eq!(px(&raster, 14, 20), (0, 0), "nothing outside the ring");
    }

    #[test]
    fn ring_border_draws_only_near_the_boundary() {
        let mut raster = UiRaster {
            rgba: vec![0; 40 * 40 * 4],
            w: 40,
            h: 40,
        };
        let rect = phys_rect(10.0, 10.0, 20.0, 20.0);
        ring_border(&mut raster, rect, 5.0, 2.0, Color32::WHITE);
        let a = |x: u32, y: u32| raster.rgba[((y * 40 + x) * 4 + 3) as usize];
        // Middle: no border.
        assert_eq!(a(20, 20), 0);
        // Edge: border present.
        assert!(a(10, 20) > 200, "left edge alpha {}", a(10, 20));
        assert!(a(20, 10) > 200, "top edge alpha {}", a(20, 10));
    }

    // Real-path centering regression (plan-06 QA): with the REAL cosmic
    // measurer, the pill text must sit centered inside its panel after the
    // physical raster (pins the measure→panel→raster seam against the
    // plan-02 spike's scale-mismatch class of bugs). Derived from a
    // diagnostic session with the on-screen magenta border (which the user
    // confirmed reads centered).
    #[test]
    fn pill_text_is_centered_in_panel_real_path() {
        use crate::text::CosmicMeasurer;
        use crate::view::{Measurers, ViewOpts, pet_layout, window_size};

        use fastpets_pet::{Reaction, SpriteState};

        let engine = crate::text::TextEngine::new();
        let pill_m = CosmicMeasurer::new(&engine, crate::view::PILL_FONT_PX);
        let bubble_m = CosmicMeasurer::new(&engine, crate::view::BUBBLE_FONT_PX);
        let measurers = Measurers {
            pill: &pill_m,
            bubble: &bubble_m,
        };
        let (w, h) = window_size(0.75);
        let opts = ViewOpts {
            scale: 0.75,
            flip_x: false,
            window_w: w,
            window_h: h,
            reduced_motion: false,
            unread_logs: None,
        };
        for label in ["Waiting", "Working", "Hi"] {
            let snap = fastpets_state::PetSnapshot {
                reaction: Reaction::Waiting,
                sprite_state: SpriteState::Waiting,
                sprite_started_at_ms: 0,
                pill_label: Some(label),
                bubble_message: None,
                visible: true,
                sessions_mode: false,
                running_sessions: 0,
            };
            let layout = pet_layout(
                &snap,
                5_000,
                &opts,
                fastpets_pet::AtlasLayout::v2(),
                &fastpets_pet::InkMetrics::geometric(),
                &measurers,
            );
            let scale = 2.0f32;
            let raster = rasterize_ui(
                &engine,
                &layout,
                (w * scale) as u32,
                (h * scale) as u32,
                scale,
            );

            let pill = layout.pill.as_ref().unwrap();
            let px = (pill.rect.x * scale).round() as u32;
            let py = (pill.rect.y * scale).round() as u32;
            let pwid = (pill.rect.w * scale).round() as u32;
            let phei = (pill.rect.h * scale).round() as u32;
            // Panel + WHITE-text ink bounding boxes.
            let mut pmin = (u32::MAX, u32::MAX);
            let mut pmax = (0u32, 0u32);
            let mut tmin = (u32::MAX, u32::MAX);
            let mut tmax = (0u32, 0u32);
            for y in py.saturating_sub(4)..py + phei + 4 {
                for x in px.saturating_sub(4)..px + pwid + 4 {
                    let i = ((y * raster.w + x) * 4) as usize;
                    let (r, g, b, a) = (
                        raster.rgba[i],
                        raster.rgba[i + 1],
                        raster.rgba[i + 2],
                        raster.rgba[i + 3],
                    );
                    if a > 0 {
                        pmin.0 = pmin.0.min(x);
                        pmin.1 = pmin.1.min(y);
                        pmax.0 = pmax.0.max(x);
                        pmax.1 = pmax.1.max(y);
                        if a > 200 && r > 220 && g > 220 && b > 220 {
                            tmin.0 = tmin.0.min(x);
                            tmin.1 = tmin.1.min(y);
                            tmax.0 = tmax.0.max(x);
                            tmax.1 = tmax.1.max(y);
                        }
                    }
                }
            }
            assert!(tmax.0 > tmin.0, "no text ink found for {label}");
            let left_gap = tmin.0 - pmin.0;
            let right_gap = pmax.0 - tmax.0;
            assert!(
                (left_gap as i32 - right_gap as i32).abs() <= 2,
                "{label}: text not centered in panel (L={left_gap} R={right_gap})"
            );
        }
    }
}
