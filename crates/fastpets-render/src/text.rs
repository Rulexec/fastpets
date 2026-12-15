//! cosmic-text plumbing: the production [`TextMeasurer`] plus glyph
//! rasterization for the UI layer.
//!
//! **The plan-02 spike defect and its fix (SPIKES.md finding 4):** the
//! spike pre-scaled `Metrics` by the device scale factor AND passed the
//! same factor to `LayoutGlyph::physical`, double-scaling glyphs —
//! oversized text with a panel that only showed its end circles. Here the
//! buffer is laid out entirely in LOGICAL points (`Metrics::new(px, px ×
//! 1.35)` with NO `.scale()`); the device factor is applied exactly once,
//! inside `LayoutGlyph::physical`, when converting to pixel placements —
//! which also makes `font_size × scale` the raster size (crisp on retina).
//! Measurement always happens BEFORE panels are sized (via the
//! [`crate::view::TextMeasurer`] seam), so pill/bubble geometry follows
//! the text, never the other way around.

use std::sync::Mutex;

use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache, SwashContent};

use crate::view::{LINE_HEIGHT_FACTOR, TextLayout, TextMeasurer, UNLIMITED_WIDTH};

/// Shared cosmic-text state: the font database is expensive to build, so
/// one instance serves measuring + rasterizing for the process lifetime.
pub struct TextEngine {
    font_system: Mutex<FontSystem>,
    swash_cache: Mutex<SwashCache>,
}

impl TextEngine {
    pub fn new() -> Self {
        Self {
            font_system: Mutex::new(FontSystem::new()),
            swash_cache: Mutex::new(SwashCache::new()),
        }
    }

    /// Lock the font system (callers keep the critical section short).
    fn with_font_system<T>(&self, f: impl FnOnce(&mut FontSystem) -> T) -> T {
        f(&mut self.font_system.lock().expect("font system mutex"))
    }
}

impl Default for TextEngine {
    fn default() -> Self {
        Self::new()
    }
}

/// A [`TextMeasurer`] backed by cosmic-text, one per text style. All
/// layout is in logical points; word-wrap uses cosmic's own wrapping at
/// `max_width` (greedy per-glyph-cluster with proper break
/// opportunities), so the wrapped lines here are what gets rasterized.
pub struct CosmicMeasurer<'a> {
    engine: &'a TextEngine,
    /// Logical font size in px.
    pub font_px: f32,
}

impl<'a> CosmicMeasurer<'a> {
    pub fn new(engine: &'a TextEngine, font_px: f32) -> Self {
        Self { engine, font_px }
    }
}

impl TextMeasurer for CosmicMeasurer<'_> {
    fn measure(&self, text: &str, max_width: f32) -> TextLayout {
        let metrics = Metrics::new(self.font_px, self.font_px * LINE_HEIGHT_FACTOR);
        self.engine.with_font_system(|font_system| {
            let mut buffer = Buffer::new(font_system, metrics);
            let width = max_width.min(UNLIMITED_WIDTH);
            buffer.set_size(Some(width), Some(f32::MAX));
            buffer.set_text(
                text,
                &Attrs::new().family(Family::SansSerif),
                Shaping::Advanced,
                None,
            );
            buffer.shape_until_scroll(font_system, false);

            // Rebuild the visual lines from the glyphs' byte ranges (a
            // logical line can wrap into several visual runs).
            let mut lines = Vec::new();
            let mut height = 0.0_f32;
            let mut max_line_width = 0.0_f32;
            for run in buffer.layout_runs() {
                let mut line = String::new();
                for glyph in run.glyphs {
                    line.push_str(&run.text[glyph.start..glyph.end]);
                }
                max_line_width = max_line_width.max(run.line_w);
                height += run.line_height;
                lines.push(line);
            }
            if lines.is_empty() {
                // Empty input: report one empty line at full line height.
                lines.push(String::new());
                height = metrics.line_height;
            }
            TextLayout {
                height,
                line_count: lines.len() as u32,
                wrapped_lines: lines,
                max_line_width,
            }
        })
    }
}

/// A glyph placed on the UI scratch surface, in PHYSICAL pixels.
pub struct PlacedGlyph {
    /// Physical x of the glyph's placement box (left edge).
    pub x: i32,
    /// Physical y of the glyph's placement box (top edge).
    pub y: i32,
    /// Rasterization cache key (includes `font_size × scale`).
    pub cache_key: cosmic_text::CacheKey,
}

/// Lay out `lines` (already wrapped) inside a `wrap_width` (logical) and
/// return glyph placements in physical pixels, relative to
/// `(origin_x, origin_y)` — the panel's text-block top-left in physical
/// px. The device scale factor is applied exactly once, here.
pub fn layout_lines_physical(
    engine: &TextEngine,
    lines: &[String],
    wrap_width: f32,
    font_px: f32,
    scale: f32,
    origin_x: f32,
    origin_y: f32,
) -> Vec<PlacedGlyph> {
    let metrics = Metrics::new(font_px, font_px * LINE_HEIGHT_FACTOR);
    let text = lines.join("\n");
    engine.with_font_system(|font_system| {
        let mut buffer = Buffer::new(font_system, metrics);
        buffer.set_size(Some(wrap_width), Some(f32::MAX));
        buffer.set_text(
            &text,
            &Attrs::new().family(Family::SansSerif),
            Shaping::Advanced,
            None,
        );
        buffer.shape_until_scroll(font_system, false);

        let mut glyphs = Vec::new();
        for run in buffer.layout_runs() {
            // Physical offset of this run's baseline within the panel.
            let offset = (origin_x, origin_y + run.line_y * scale);
            for glyph in run.glyphs {
                let physical = glyph.physical(offset, scale);
                glyphs.push(PlacedGlyph {
                    x: physical.x,
                    y: physical.y,
                    cache_key: physical.cache_key,
                });
            }
        }
        glyphs
    })
}

/// Blit one glyph onto a straight-alpha RGBA scratch with a solid color,
/// source-over (the plan-02 spike's compositing loop, fixed up).
pub fn blit_glyph(
    engine: &TextEngine,
    scratch: &mut [u8],
    scratch_w: u32,
    scratch_h: u32,
    glyph: &PlacedGlyph,
    color: crate::view::Color32,
) -> usize {
    let mut font_system = engine.font_system.lock().expect("font system mutex");
    let mut swash_cache = engine.swash_cache.lock().expect("swash mutex");
    let image = match swash_cache.get_image(&mut font_system, glyph.cache_key) {
        Some(image) => image,
        None => return 0,
    };
    let placement = &image.placement;
    let [cr, cg, cb, _] = color.0;
    let mut blitted = 0usize;
    for off_y in 0..placement.height as i32 {
        for off_x in 0..placement.width as i32 {
            let gx = glyph.x + placement.left + off_x;
            let gy = glyph.y - placement.top + off_y;
            if gx < 0 || gy < 0 || gx >= scratch_w as i32 || gy >= scratch_h as i32 {
                continue;
            }
            let src_i = (off_y as u32 * placement.width + off_x as u32) as usize;
            let (r, g, b, a) = match image.content {
                SwashContent::Mask => (cr, cg, cb, image.data[src_i]),
                // Color glyph (emoji): swash gives PREMULTIPLIED RGBA —
                // unpremultiply so the texture stays straight-alpha.
                SwashContent::Color => {
                    let i4 = src_i * 4;
                    let (pr, pg, pb, pa) = (
                        image.data[i4],
                        image.data[i4 + 1],
                        image.data[i4 + 2],
                        image.data[i4 + 3],
                    );
                    if pa == 0 {
                        (0, 0, 0, 0)
                    } else {
                        (
                            (u16::from(pr) * 255 / u16::from(pa)).min(255) as u8,
                            (u16::from(pg) * 255 / u16::from(pa)).min(255) as u8,
                            (u16::from(pb) * 255 / u16::from(pa)).min(255) as u8,
                            pa,
                        )
                    }
                }
                _ => continue,
            };
            if a == 0 {
                continue;
            }
            let di = ((gy as u32 * scratch_w + gx as u32) * 4) as usize;
            blend_source_over(scratch, di, r, g, b, a);
            blitted += 1;
        }
    }
    blitted
}

/// Straight-alpha source-over blend of `(r, g, b, a)` into `scratch` at
/// byte offset `di` (pub(crate) for the UI rasterizer).
pub(crate) fn blend_source_over(scratch: &mut [u8], di: usize, r: u8, g: u8, b: u8, a: u8) {
    let sa = u32::from(a);
    let da = u32::from(scratch[di + 3]);
    let out_a = sa + da * (255 - sa) / 255;
    if out_a == 0 {
        scratch[di] = 0;
        scratch[di + 1] = 0;
        scratch[di + 2] = 0;
        scratch[di + 3] = 0;
        return;
    }
    for (c, s) in [(di, r), (di + 1, g), (di + 2, b)] {
        let v = (u32::from(s) * sa + u32::from(scratch[c]) * da * (255 - sa) / 255) / out_a;
        scratch[c] = v.min(255) as u8;
    }
    scratch[di + 3] = out_a.min(255) as u8;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blend_source_over_matches_reference() {
        // Destination opaque red, source half-transparent blue.
        let mut px = [200u8, 30, 30, 255];
        blend_source_over(&mut px, 0, 0, 0, 255, 128);
        let sa = 128u32;
        let da = 255u32;
        let out_a = sa + da * (255 - sa) / 255;
        assert_eq!(out_a, 255);
        let expect_r = (200 * da * (255 - sa) / 255) / out_a;
        assert_eq!(px[0] as u32, expect_r.min(255));
        assert_eq!(px[3], 255);

        // Onto fully transparent: result is the source, unchanged.
        let mut px = [17u8, 17, 17, 0];
        blend_source_over(&mut px, 0, 10, 20, 30, 99);
        assert_eq!(px, [10, 20, 30, 99]);
    }

    #[test]
    fn cosmic_measurer_wraps_and_reports_widths() {
        // Real fonts: "Working" is one line, a couple of words wide; a
        // long sentence wraps into several narrower-than-max lines.
        let engine = TextEngine::new();
        let measurer = CosmicMeasurer {
            engine: &engine,
            font_px: 13.0,
        };
        let single = measurer.measure("Working", UNLIMITED_WIDTH);
        assert_eq!(single.line_count, 1);
        assert_eq!(single.wrapped_lines, vec!["Working".to_owned()]);
        assert!(single.max_line_width > 20.0 && single.max_line_width < 120.0);

        let long = "the quick brown fox jumps over the lazy dog again and again";
        let wrapped = measurer.measure(long, 140.0);
        assert!(wrapped.line_count >= 2, "must wrap at 140 px");
        assert!(
            wrapped.max_line_width <= 140.0 + 0.5,
            "wrapped lines respect max_width"
        );
        // Reassembling the words preserves the message (whitespace may
        // differ across wrap points).
        let joined: String = wrapped
            .wrapped_lines
            .iter()
            .map(|l| l.trim())
            .collect::<Vec<_>>()
            .join(" ");
        let normalized = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
        assert_eq!(normalized(&joined), normalized(long));

        // Empty text: one empty line, no panic.
        let empty = measurer.measure("", 100.0);
        assert_eq!(empty.line_count, 1);
        assert_eq!(empty.wrapped_lines, vec![String::new()]);
    }

    #[test]
    fn layout_lines_physical_places_glyphs_in_order() {
        // Two short lines: glyphs placed below each other (monotonic y).
        let engine = TextEngine::new();
        let lines = vec!["hello".to_owned(), "world".to_owned()];
        let glyphs = layout_lines_physical(&engine, &lines, 200.0, 14.0, 2.0, 10.0, 20.0);
        assert!(!glyphs.is_empty());
        // All x ≥ origin (10 physical) and y ≥ origin (20 physical).
        assert!(glyphs.iter().all(|g| g.x >= 10));
        assert!(glyphs.iter().all(|g| g.y >= 20));
        // Second line starts measurably lower than the first line's top.
        let max_first_line = 20.0 + 14.0 * 1.35 * 2.0;
        assert!(
            glyphs.iter().any(|g| g.y as f32 > max_first_line),
            "second line must sit below the first (line height × scale)"
        );
    }
}
