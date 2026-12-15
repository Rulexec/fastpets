//! Double-click detection (plan 11): a pure chain that turns two left
//! presses within [`DOUBLE_CLICK_MS`] into one double-click signal —
//! no windowing, no clock reads (time is a parameter, the `schedule`
//! pattern). The window layer gates each press on ink (the same gate
//! `drag_window` uses) and feeds the chain; the chain owns the rest.

/// Two presses within this window count as one double click (ms).
pub const DOUBLE_CLICK_MS: u64 = 500;

/// Window movement beyond this distance (logical points) while pressed
/// marks the press as a drag and resets the chain.
pub const DRAG_SLOP_PX: f32 = 4.0;

/// One completed click: press + release, no drag. `at_ms` is the PRESS
/// time — "two left presses within 500 ms" compares press times.
#[derive(Debug, Clone, Copy)]
struct CleanClick {
    at_ms: u64,
}

/// A press in flight: its press time (stamped on the clean click a
/// later release commits), the anchor of the first `Moved` sample after
/// the press (≈ the press position — the window cannot have moved far
/// before its first move event), and the drag verdict.
#[derive(Debug, Clone, Copy)]
struct PressState {
    at_ms: u64,
    anchor: Option<(f32, f32)>,
    dragged: bool,
}

/// The click chain. Never repaints, never touches the window — the
/// caller acts on `press` returning `true`.
#[derive(Debug, Default)]
pub struct ClickChain {
    last_click: Option<CleanClick>,
    press: Option<PressState>,
}

impl ClickChain {
    /// A fresh chain.
    pub fn new() -> Self {
        Self::default()
    }

    /// A left press (the caller gates on ink FIRST). Returns `true`
    /// when this press completes a double click — the second press
    /// within [`DOUBLE_CLICK_MS`] of a prior clean click — and then the
    /// chain resets COMPLETELY: the completing press does not seed a new
    /// chain (its release no-ops), so a triple click is one gesture and
    /// not two stacked double clicks. The drag after a fired press
    /// still works — `drag_window` is independent of the chain. A press
    /// with no intervening release abandons any in-flight press (a
    /// missed release).
    pub fn press(&mut self, now_ms: u64) -> bool {
        let double = self
            .last_click
            .is_some_and(|click| now_ms.saturating_sub(click.at_ms) <= DOUBLE_CLICK_MS);
        self.last_click = None;
        if double {
            self.press = None;
            return true;
        }
        self.press = Some(PressState {
            at_ms: now_ms,
            anchor: None,
            dragged: false,
        });
        false
    }

    /// Window movement while pressed (the window's CURRENT anchor, in
    /// logical points). The first sample becomes the press anchor; any
    /// later sample beyond [`DRAG_SLOP_PX`] of it marks the press as a
    /// drag and resets the chain (a dragging press can never complete a
    /// double click). Ignored when no press is in flight.
    pub fn moved(&mut self, anchor: (f32, f32)) {
        let Some(press) = self.press.as_mut() else {
            return;
        };
        match press.anchor {
            None => press.anchor = Some(anchor),
            Some((ax, ay)) => {
                let dx = anchor.0 - ax;
                let dy = anchor.1 - ay;
                if dx * dx + dy * dy > DRAG_SLOP_PX * DRAG_SLOP_PX {
                    press.dragged = true;
                    // A press that drags the window resets the chain.
                    self.last_click = None;
                }
            }
        }
    }

    /// A release. Commits the press as a clean click (stamped with the
    /// press time, so the window compares press-to-press) unless it
    /// dragged. A drag release consumes the press without committing
    /// anything.
    pub fn release(&mut self, _now_ms: u64) {
        let Some(press) = self.press.take() else {
            return;
        };
        if !press.dragged {
            self.last_click = Some(CleanClick { at_ms: press.at_ms });
        }
    }

    /// Drop everything (a press outside the ink gate resets the chain —
    /// plan 11: only presses over grabbable ink count).
    pub fn reset(&mut self) {
        self.last_click = None;
        self.press = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Drive one clean click (press + release at the given press time).
    fn click(chain: &mut ClickChain, at_ms: u64) {
        assert!(
            !chain.press(at_ms),
            "a lone press never completes a double click"
        );
        chain.release(at_ms + 50);
    }

    #[test]
    fn two_presses_within_the_window_double_click() {
        let mut chain = ClickChain::new();
        click(&mut chain, 1_000);
        assert!(
            chain.press(1_000 + DOUBLE_CLICK_MS),
            "exactly at the window edge still counts"
        );
        // The chain reset completely: the completing press seeded
        // nothing, so its release no-ops and the next lone press does
        // not fire.
        chain.release(1_700);
        assert!(
            !chain.press(1_900),
            "no chain survived the fired double click"
        );
        chain.release(1_950); // this press commits a fresh clean click
        assert!(chain.press(2_100), "a fresh pair fires again");
    }

    #[test]
    fn presses_beyond_the_window_do_not_double_click() {
        let mut chain = ClickChain::new();
        click(&mut chain, 1_000);
        // 800 ms apart (the plan QA number): no double click…
        assert!(!chain.press(1_800));
        // …but that press becomes the new chain's first click.
        chain.release(1_850);
        assert!(chain.press(2_100), "the second pair fires instead");
    }

    #[test]
    fn single_clicks_well_apart_fire_nothing() {
        let mut chain = ClickChain::new();
        click(&mut chain, 1_000);
        chain.release(1_100); // no press in flight: ignored
        click(&mut chain, 5_000); // a clean later single click
        click(&mut chain, 9_000); // and another, far apart
        assert!(
            !chain.press(9_000 + DOUBLE_CLICK_MS + 100),
            "beyond the window: a single click, not a pair"
        );
    }

    #[test]
    fn a_drag_between_or_during_clicks_resets_the_chain() {
        // The plan QA shape "double-click then drag at once": the event
        // fires at the second press; a later drag cannot undo it, and a
        // fresh pair after the drag fires again.
        let mut chain = ClickChain::new();
        click(&mut chain, 1_000);
        assert!(chain.press(1_200), "the event fires at the second press");
        chain.moved((10.0, 10.0)); // the drag starts (first sample = anchor)
        chain.moved((10.0, 15.0)); // 5 px — beyond the 4 px slop
        chain.release(1_300); // no-ops: the chain already reset on fire
        click(&mut chain, 2_000);
        assert!(
            chain.press(2_100),
            "after the fired double click + drag, a fresh pair fires"
        );

        // A click that DRAGS never becomes a clean click: a follow-up
        // press inside the window is NOT a double click.
        let mut chain = ClickChain::new();
        assert!(!chain.press(1_000));
        chain.moved((0.0, 0.0));
        chain.moved((50.0, 0.0)); // a big drag
        chain.release(1_100); // dragged → not a clean click
        assert!(
            !chain.press(1_200),
            "the dragged click was never clean — no double click"
        );
        // That second press completes a clean click of its own…
        chain.release(1_300);
        assert!(chain.press(1_400), "a fresh pair after the drag works");
    }

    #[test]
    fn small_jitter_movement_stays_a_clean_click() {
        // A hand-tremor double click: the window wiggles 2 px (under the
        // slop) between the clicks — still a double click.
        let mut chain = ClickChain::new();
        assert!(!chain.press(1_000));
        chain.moved((5.0, 5.0));
        chain.moved((6.5, 5.0)); // 1.5 px: inside the slop
        chain.release(1_050);
        assert!(chain.press(1_200));
    }

    #[test]
    fn exactly_at_the_slop_is_still_a_click() {
        // "Beyond the slop" is strictly greater: a 4 px move stays clean.
        let mut chain = ClickChain::new();
        assert!(!chain.press(1_000));
        chain.moved((0.0, 0.0));
        chain.moved((4.0, 0.0)); // exactly DRAG_SLOP_PX
        chain.release(1_050);
        assert!(chain.press(1_200));
    }

    #[test]
    fn a_press_outside_the_gate_resets_the_chain() {
        let mut chain = ClickChain::new();
        click(&mut chain, 1_000);
        chain.reset(); // the render layer's ink-gate failure
        assert!(!chain.press(1_100), "no stored click survives the reset");
        chain.release(1_150);
        click(&mut chain, 2_000);
        assert!(chain.press(2_100), "a fresh pair after the reset works");
    }

    #[test]
    fn a_second_press_without_a_release_abandons_the_first() {
        // Defensive: winit pairs presses with releases, but a stray
        // second press must never fire off an un-released press.
        let mut chain = ClickChain::new();
        assert!(!chain.press(1_000));
        assert!(!chain.press(1_100), "no clean click exists yet");
        chain.release(1_150);
        // The abandoned press#1 never committed; press#2's release
        // commits click@1_100 — so a THIRD press within the window fires.
        assert!(chain.press(1_400));
    }

    #[test]
    fn moved_without_a_press_is_ignored() {
        let mut chain = ClickChain::new();
        chain.moved((100.0, 100.0)); // no press: ignored, no panic
        click(&mut chain, 1_000);
        assert!(chain.press(1_200));
    }
}
