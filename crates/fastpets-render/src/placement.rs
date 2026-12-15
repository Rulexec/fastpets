//! Window placement math (plan 06): logical-point geometry, pure and
//! unit-tested — the windowing layer only converts winit monitor handles
//! into [`MonitorRect`]s and applies what this module computes.
//!
//! - The sprite's bottom-center sits at the saved **anchor**
//!   (`window.x/y`); the window rect is `(anchor_x − w/2, anchor_y − h)`.
//! - On startup the anchor is clamped into a connected monitor: the one
//!   containing the point, else the nearest, with a 25 px margin (winit
//!   exposes monitor geometry but not macOS menu-bar/dock insets; the
//!   margin approximates them — overlap edge cases accepted, plan 06).
//! - No saved anchor → a sensible default inside the primary monitor.

use crate::view::Rect;

/// Clamp margin between the window rect and the monitor edges (logical
/// px). Approximates the menu bar / dock on macOS.
pub const MONITOR_MARGIN: f32 = 25.0;

/// A monitor's usable bounds in logical points (global display space).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonitorRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl MonitorRect {
    /// Whether a point lies inside this monitor.
    pub fn contains(self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }

    fn center(self) -> (f32, f32) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
}

/// The window rect for an anchor: the sprite's bottom-center (the anchor)
/// maps to `(x − w/2, y − h)` for a window of `(w, h)`.
pub fn window_rect_from_anchor(anchor: (f32, f32), window_w: f32, window_h: f32) -> Rect {
    Rect {
        x: anchor.0 - window_w / 2.0,
        y: anchor.1 - window_h,
        w: window_w,
        h: window_h,
    }
}

/// The anchor for a window rect (the inverse of [`window_rect_from_anchor`]).
pub fn anchor_from_window_rect(rect: Rect) -> (f32, f32) {
    (rect.x + rect.w / 2.0, rect.y + rect.h)
}

/// Pick the monitor for an anchor: the one containing the point, else the
/// nearest by center distance. Empty monitor lists yield `None` (callers
/// then skip clamping entirely).
pub fn choose_monitor(anchor: (f32, f32), monitors: &[MonitorRect]) -> Option<&MonitorRect> {
    if let Some(inside) = monitors
        .iter()
        .find(|monitor| monitor.contains(anchor.0, anchor.1))
    {
        return Some(inside);
    }
    monitors.iter().min_by(|a, b| {
        let da = dist_sq(anchor, a.center());
        let db = dist_sq(anchor, b.center());
        da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
    })
}

fn dist_sq(a: (f32, f32), b: (f32, f32)) -> f32 {
    let dx = a.0 - b.0;
    let dy = a.1 - b.1;
    dx * dx + dy * dy
}

/// Clamp a window rect into a monitor with [`MONITOR_MARGIN`] slack. A
/// window larger than the monitor's inner area pins to the monitor's
/// top-left + margin (never inverted, never off-monitor).
pub fn clamp_into_monitor(rect: Rect, monitor: MonitorRect) -> Rect {
    let min_x = monitor.x + MONITOR_MARGIN;
    let max_x = monitor.x + monitor.w - MONITOR_MARGIN - rect.w;
    let min_y = monitor.y + MONITOR_MARGIN;
    let max_y = monitor.y + monitor.h - MONITOR_MARGIN - rect.h;
    Rect {
        x: rect.x.clamp(min_x, max_x.max(min_x)),
        y: rect.y.clamp(min_y, max_y.max(min_y)),
        ..rect
    }
}

/// Default anchor when the config has none: bottom-right-ish of the
/// monitor (clear of the Dock, away from screen corners).
pub fn default_anchor(monitor: MonitorRect) -> (f32, f32) {
    (monitor.x + monitor.w - 220.0, monitor.y + monitor.h - 60.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRIMARY: MonitorRect = MonitorRect {
        x: 0.0,
        y: 0.0,
        w: 1512.0,
        h: 982.0,
    };
    /// A secondary monitor to the right, vertically offset.
    const SECONDARY: MonitorRect = MonitorRect {
        x: 1512.0,
        y: -100.0,
        w: 1920.0,
        h: 1080.0,
    };

    #[test]
    fn window_rect_places_anchor_at_bottom_center() {
        // scale 0.75 → window 320 × 296.
        let rect = window_rect_from_anchor((400.0, 800.0), 320.0, 296.0);
        assert_eq!(
            (rect.x, rect.y, rect.w, rect.h),
            (240.0, 504.0, 320.0, 296.0)
        );
        // Anchor recovery is the exact inverse.
        assert_eq!(anchor_from_window_rect(rect), (400.0, 800.0));
    }

    #[test]
    fn choose_monitor_containing_then_nearest() {
        let monitors = [PRIMARY, SECONDARY];
        // Inside primary.
        assert_eq!(choose_monitor((100.0, 100.0), &monitors), Some(&PRIMARY));
        // Inside secondary.
        assert_eq!(choose_monitor((2000.0, 300.0), &monitors), Some(&SECONDARY));
        // Outside both → nearest by center distance: primary center
        // (756, 491), secondary center (2472, 440). Point (1400, -900):
        // d² primary ≈ 644² + 1391² ≈ 2.37e6; secondary ≈ 1072² + 1340²
        // ≈ 2.92e6 → primary.
        assert_eq!(choose_monitor((1400.0, -900.0), &monitors), Some(&PRIMARY));
        // Empty list → None (caller skips clamping).
        assert_eq!(choose_monitor((0.0, 0.0), &[]), None);
    }

    #[test]
    fn clamp_pulls_off_screen_anchor_back_in() {
        // Anchor saved on an unplugged secondary monitor (2000, 500) with
        // no monitors left → clamp against primary: window 320×296 at
        // (1840, 204) stays inside once clamped.
        let rect = window_rect_from_anchor((2000.0, 500.0), 320.0, 296.0);
        let clamped = clamp_into_monitor(rect, PRIMARY);
        assert!(clamped.x >= PRIMARY.x + MONITOR_MARGIN);
        assert!(clamped.right() <= PRIMARY.x + PRIMARY.w - MONITOR_MARGIN);
        assert!(clamped.y >= PRIMARY.y + MONITOR_MARGIN);
        assert!(clamped.bottom() <= PRIMARY.y + PRIMARY.h - MONITOR_MARGIN);
        // Size untouched.
        assert_eq!((clamped.w, clamped.h), (320.0, 296.0));
    }

    #[test]
    fn clamp_keeps_on_screen_rect_unchanged_when_it_fits() {
        let rect = window_rect_from_anchor((400.0, 800.0), 320.0, 296.0);
        let clamped = clamp_into_monitor(rect, PRIMARY);
        assert_eq!(clamped, rect, "already inside → untouched");
    }

    #[test]
    fn clamp_oversized_window_pins_top_left_without_inverting() {
        // Window wider than the monitor's inner area: clamp to margin.
        let huge = Rect {
            x: 900.0,
            y: 900.0,
            w: 2000.0,
            h: 1000.0,
        };
        let clamped = clamp_into_monitor(huge, PRIMARY);
        assert_eq!(clamped.x, PRIMARY.x + MONITOR_MARGIN);
        assert_eq!(clamped.y, PRIMARY.y + MONITOR_MARGIN);
        assert_eq!((clamped.w, clamped.h), (2000.0, 1000.0));
    }

    #[test]
    fn default_anchor_is_inside_the_monitor() {
        let (ax, ay) = default_anchor(PRIMARY);
        assert!(PRIMARY.contains(ax, ay));
        let rect = clamp_into_monitor(window_rect_from_anchor((ax, ay), 320.0, 296.0), PRIMARY);
        assert_eq!(rect, window_rect_from_anchor((ax, ay), 320.0, 296.0));
    }

    #[test]
    fn anchor_rect_clamp_roundtrip_end_to_end() {
        // The startup pipeline: saved anchor → window rect → clamp → the
        // window we actually position; its anchor is the clamped anchor.
        let monitors = [PRIMARY, SECONDARY];
        let anchor = (1600.0, -200.0); // on the secondary
        let (w, h) = (320.0, 296.0);
        let rect = window_rect_from_anchor(anchor, w, h);
        let monitor = choose_monitor(anchor, &monitors).copied().unwrap();
        let clamped = clamp_into_monitor(rect, monitor);
        // Clamped rect sits inside the chosen monitor.
        assert!(clamped.x >= monitor.x + MONITOR_MARGIN - f32::EPSILON);
        assert!(clamped.right() <= monitor.x + monitor.w - MONITOR_MARGIN + f32::EPSILON);
        assert!(clamped.y >= monitor.y + MONITOR_MARGIN - f32::EPSILON);
        assert!(clamped.bottom() <= monitor.y + monitor.h - MONITOR_MARGIN + f32::EPSILON);
    }
}
