//! macOS platform glue for plan-08 click-through dragging: the three
//! AppKit capabilities winit does not expose —
//!
//! - a **global mouse-moved monitor** (`NSEvent` global monitor; mouse
//!   monitors need no TCC permission). While the window is
//!   click-through it receives NO events at all, so this monitor is
//!   the cursor's only information channel; it converts the global
//!   location to window-local logical coordinates and forwards it as
//!   [`crate::RenderEvent::CursorMoved`] through the event-loop proxy
//!   (the timer-thread pattern) — but ONLY when the point is inside
//!   the frame: a cursor outside the window can never be ink, so
//!   outside moves are dropped inside the monitor block without
//!   waking the loop (the perf-critical common case is the cursor
//!   moving anywhere else on the screen). It observes only — global
//!   monitors cannot intercept.
//! - **`setIgnoresMouseEvents`** — the click-through flip itself,
//!   called only on state transitions (never per move).
//! - **`NSEvent::mouseLocation`** — the 750 ms watchdog probe, a
//!   cursor source that survives whatever the monitor misses.
//!
//! Electron's `setIgnoreMouseEvents(true, { forward: true })` gives an
//! ignoring window forwarded mouse events; native AppKit has no such
//! feature, hence the monitor. macOS does NOT per-pixel hit-test
//! non-opaque windows (winit already sets `setOpaque(false)` + clear
//! background), so there is no lazier native shortcut.
//!
//! Everything here is **main-thread only** (the monitor handler runs on
//! the registering thread = the winit loop thread); all call sites are
//! window-event/user-event handlers inside `window.rs`. On other
//! targets everything is a no-op and the crate behaves exactly as
//! before plan 08.

use std::sync::{Arc, Mutex};

/// The pet window's AppKit frame in points, in the GLOBAL bottom-left
/// coordinate space: `(x, y, width, height)`. Plain `f64`s so the
/// monitor block can read it without touching an `!Send` window object.
/// Written on window creation and on moves (both main-thread).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frame {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// Shared frame holder; `Mutex<Option<Frame>>` in an `Arc`.
pub type FrameCache = Arc<Mutex<Option<Frame>>>;

/// An empty frame cache (the monitor stays quiet until the first
/// `refresh_frame`).
pub fn frame_cache() -> FrameCache {
    Arc::new(Mutex::new(None))
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ptr::NonNull;

    use block2::StackBlock;
    use objc2::MainThreadMarker;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2_app_kit::{NSEvent, NSEventMask, NSView, NSWindow};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::event_loop::EventLoopProxy;
    use winit::window::Window;

    use super::{Frame, FrameCache};
    use crate::RenderEvent;

    thread_local! {
        /// The global-monitor token: AppKit keeps observing only while
        /// it is alive. Leaked for the process lifetime (installed once).
        static MONITOR: std::cell::RefCell<Option<Retained<AnyObject>>> =
            const { std::cell::RefCell::new(None) };
    }

    /// The winit window's `NSWindow`, main thread only, for transient
    /// calls (winit 0.30 has no `ns_window()` accessor; the raw-window-
    /// handle AppKit handle carries only the NSView, so hop
    /// view→window). `None` off the main thread (never happens from our
    /// call sites), on a non-AppKit handle, or before the view is
    /// installed in a window.
    fn ns_window(window: &Window) -> Option<Retained<NSWindow>> {
        MainThreadMarker::new()?;
        let raw = window.window_handle().ok()?.as_raw();
        let RawWindowHandle::AppKit(app_kit) = raw else {
            return None;
        };
        let view: &NSView = unsafe { app_kit.ns_view.cast::<NSView>().as_ref() };
        view.window()
    }

    /// Global bottom-left point → window-local TOP-LEFT logical point
    /// (winit's coordinate convention). Borderless window: content
    /// frame == window frame, points == logical.
    fn to_local(x: f64, y: f64, frame: Frame) -> (f32, f32) {
        let local_x = x - frame.x;
        let local_y = frame.h - (y - frame.y);
        (local_x as f32, local_y as f32)
    }

    /// Whether a window-local point is inside the frame's content rect
    /// (half-open, matching the hit test). The monitor's pre-filter:
    /// the cursor can only be ink INSIDE the window, so outside events
    /// are dropped in the block itself — no event-loop wakeup, no hit
    /// test, no proxy round-trip (the perf-critical common case: the
    /// cursor moving anywhere else on the screen).
    fn inside_frame(x: f32, y: f32, frame: Frame) -> bool {
        (0.0..frame.w as f32).contains(&x) && (0.0..frame.h as f32).contains(&y)
    }

    pub fn install_cursor_monitor(proxy: EventLoopProxy<RenderEvent>, cache: FrameCache) {
        // Read `mouseLocation` (documented global bottom-left point)
        // rather than the monitor event's location: for global monitors
        // the event's own window/coords belong to the app that received
        // it; `mouseLocation` is unambiguous.
        let block = StackBlock::new(move |_event: NonNull<NSEvent>| {
            let frame = cache.lock().ok().and_then(|guard| *guard);
            let Some(frame) = frame else { return };
            let location = NSEvent::mouseLocation();
            let (x, y) = to_local(location.x, location.y, frame);
            // Pre-filter: a cursor outside the window can never be ink.
            // Dropping the event here keeps the per-move cost at one
            // cached-frame read + two float compares; the 750 ms probe
            // remains the watchdog for state stuck either way.
            if !inside_frame(x, y, frame) {
                return;
            }
            let _ = proxy.send_event(RenderEvent::CursorMoved(x, y));
        });
        match NSEvent::addGlobalMonitorForEventsMatchingMask_handler(
            NSEventMask::MouseMoved,
            &block,
        ) {
            Some(token) => MONITOR.with(|slot| *slot.borrow_mut() = Some(token)),
            None => tracing::warn!("global mouse monitor not installed — pet stays interactive"),
        }
    }

    pub fn refresh_frame(window: &Window, cache: &FrameCache) {
        let Some(ns) = ns_window(window) else { return };
        let rect = ns.frame();
        let frame = Frame {
            x: rect.origin.x,
            y: rect.origin.y,
            w: rect.size.width,
            h: rect.size.height,
        };
        if let Ok(mut guard) = cache.lock() {
            *guard = Some(frame);
        }
    }

    pub fn set_ignores_mouse_events(window: &Window, ignore: bool) {
        if let Some(ns) = ns_window(window) {
            ns.setIgnoresMouseEvents(ignore);
        }
    }

    pub fn probe_cursor(window: &Window) -> Option<(f32, f32)> {
        let ns = ns_window(window)?;
        let rect = ns.frame();
        let location = NSEvent::mouseLocation();
        Some(to_local(
            location.x,
            location.y,
            Frame {
                x: rect.origin.x,
                y: rect.origin.y,
                w: rect.size.width,
                h: rect.size.height,
            },
        ))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn local_mapping_flips_y_like_winit() {
            let frame = Frame {
                x: 100.0,
                y: 200.0,
                w: 320.0,
                h: 348.0,
            };
            // AppKit bottom-left origin → winit top-left origin.
            assert_eq!(to_local(100.0, 548.0, frame), (0.0, 0.0)); // BL corner
            assert_eq!(to_local(100.0, 200.0, frame), (0.0, 348.0)); // TL corner
            assert_eq!(to_local(260.0, 374.0, frame), (160.0, 174.0)); // center
        }

        #[test]
        fn inside_frame_is_half_open() {
            let frame = Frame {
                x: 0.0,
                y: 0.0,
                w: 320.0,
                h: 348.0,
            };
            assert!(inside_frame(0.0, 0.0, frame));
            assert!(inside_frame(319.9, 347.9, frame));
            assert!(!inside_frame(-0.1, 100.0, frame));
            assert!(!inside_frame(320.0, 100.0, frame));
            assert!(!inside_frame(100.0, 348.0, frame));
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::FrameCache;
    use crate::RenderEvent;
    use winit::event_loop::EventLoopProxy;
    use winit::window::Window;

    pub fn install_cursor_monitor(_proxy: EventLoopProxy<RenderEvent>, _cache: FrameCache) {}
    pub fn refresh_frame(_window: &Window, _cache: &FrameCache) {}
    pub fn set_ignores_mouse_events(_window: &Window, _ignore: bool) {}
    pub fn probe_cursor(_window: &Window) -> Option<(f32, f32)> {
        None
    }
}

pub use imp::{install_cursor_monitor, probe_cursor, refresh_frame, set_ignores_mouse_events};
