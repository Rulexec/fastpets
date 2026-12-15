//! Repaint scheduling (plan 06's "the part that makes fastpets cheap"):
//!
//! ```text
//! next = min(
//!     ms_to_next_frame(sprite_def, phase),   // sprite cadence: ~137 ms Running … ~917 ms Idle
//!     next_deadline_ms − now,                // overlay anim/pill end, bubble end
//!     2000 ms,                               // safety net
//! )
//! ```
//!
//! Pure and unit-tested: the window loop feeds the CURRENT snapshot (after
//! `advance_and_snapshot`) and the pet's next state-change deadline, and
//! sleeps exactly that long. Looping states always have a sprite cadence
//! (idle ≈ 917 ms), so the 2000 ms cap only matters when nothing at all is
//! pending (a finished one-shot with no bubble — or reduced motion, where
//! the sprite never changes and only state deadlines drive repaints).

use fastpets_pet::{ms_to_next_frame, sprite_state_def};
use fastpets_state::PetSnapshot;

/// Safety cap in ms: even a fully static pet repaints at least every 2 s
/// (keeps the surface alive; in practice never the minimum for pets).
pub const SAFETY_CAP_MS: u32 = 2_000;

/// Milliseconds to wait before the next repaint: the minimum of the
/// sprite's next frame boundary (`None` → ignore, a finished one-shot
/// parks on its last frame), the next state-change deadline (overlay
/// animation/pill end or bubble end; `None` → ignore), and
/// [`SAFETY_CAP_MS`].
///
/// `reduced_motion` drops the sprite cadence term (the column is pinned,
/// so frame boundaries are not repaint-worthy).
pub fn next_repaint_ms(
    now_ms: u64,
    snapshot: &PetSnapshot,
    next_deadline_ms: Option<u64>,
    reduced_motion: bool,
) -> u32 {
    let mut next = SAFETY_CAP_MS;

    if !reduced_motion {
        // Wrapping on purpose: a fresh core anchors at t = 0, so with an
        // epoch clock the phase must be taken mod 2³² to stay live (see
        // `crate::view`'s `phase_ms` — the plan-06 smoke found the
        // saturating variant storming at a constant ~69 ms in idle).
        let phase = now_ms.wrapping_sub(snapshot.sprite_started_at_ms) as u32;
        let def = sprite_state_def(snapshot.sprite_state);
        if let Some(sprite_next) = ms_to_next_frame(&def, phase) {
            next = next.min(sprite_next);
        }
    }

    if let Some(deadline) = next_deadline_ms {
        if deadline > now_ms {
            let delta = deadline - now_ms;
            next = next.min(u64::try_into(delta).unwrap_or(u32::MAX));
        } else {
            // Deadline already due: repaint immediately.
            next = 0;
        }
    }

    next
}

#[cfg(test)]
mod tests {
    use super::*;
    use fastpets_pet::SpriteState;
    use fastpets_state::{PetCommand, PetHandle, Reaction};

    fn snapshot_at(reaction: Reaction, started_at: u64) -> PetSnapshot {
        let handle = PetHandle::new();
        if reaction == Reaction::Idle {
            // A fresh core is already Idle (a no-op react): establish the
            // anchor via Working first, then set Idle at `started_at`.
            handle.apply(
                started_at,
                PetCommand::React {
                    reaction: Reaction::Working,
                },
            );
        }
        handle.apply(started_at, PetCommand::React { reaction });
        (*handle.load_snapshot()).clone()
    }

    #[test]
    fn idle_cadence_is_about_917_ms() {
        let snapshot = snapshot_at(Reaction::Idle, 1_000);
        // Idle: 6 frames over 5500 ms → frame duration 916, wrap tail 4.
        assert_eq!(next_repaint_ms(1_000, &snapshot, None, false), 916);
        assert_eq!(next_repaint_ms(1_500, &snapshot, None, false), 416);
        // Even at the wrap tail the wait never exceeds one frame duration.
        let at_wrap = next_repaint_ms(1_000 + 5_497, &snapshot, None, false);
        assert!((1..=916).contains(&at_wrap), "idle wait {at_wrap}");
    }

    #[test]
    fn running_cadence_is_136_ms() {
        let snapshot = snapshot_at(Reaction::Working, 2_000);
        // Running: 6 frames over 820 ms → frame duration 136.
        assert_eq!(next_repaint_ms(2_000, &snapshot, None, false), 136);
        assert_eq!(next_repaint_ms(2_135, &snapshot, None, false), 1);
    }

    #[test]
    fn waiting_and_review_cadences() {
        let waiting = snapshot_at(Reaction::Waiting, 0);
        assert_eq!(next_repaint_ms(0, &waiting, None, false), 168);
        let thinking = snapshot_at(Reaction::Thinking, 0);
        assert_eq!(next_repaint_ms(0, &thinking, None, false), 171);
    }

    #[test]
    fn earlier_deadline_wins() {
        let snapshot = snapshot_at(Reaction::Idle, 1_000);
        // Deadline in 300 ms beats the 916 ms sprite cadence.
        assert_eq!(next_repaint_ms(1_000, &snapshot, Some(1_300), false), 300);
        // Later deadline loses to the sprite cadence.
        assert_eq!(next_repaint_ms(1_000, &snapshot, Some(9_000), false), 916);
        // Deadline exactly now → immediate.
        assert_eq!(next_repaint_ms(1_000, &snapshot, Some(1_000), false), 0);
        // Deadline in the past (stale) → immediate, never negative.
        assert_eq!(next_repaint_ms(1_000, &snapshot, Some(900), false), 0);
        // A one-shot's animation end is a real deadline through the same
        // path: Success (jumping, frame duration 168) mid-flight.
        let success = snapshot_at(Reaction::Success, 1_000);
        // Phase 100 → next boundary 168 → 68 ms.
        assert_eq!(next_repaint_ms(1_100, &success, None, false), 68);
        // Phase 600 → next boundary 4×168 = 672 → 72 ms.
        assert_eq!(next_repaint_ms(1_600, &success, None, false), 72);
        // Deadline in 30 ms beats the 72 ms sprite term.
        assert_eq!(next_repaint_ms(1_600, &success, Some(1_630), false), 30);
    }

    #[test]
    fn safety_cap_when_nothing_pending() {
        // A finished one-shot (waving) long past its animation: no sprite
        // cadence, no deadline → exactly the 2000 ms cap.
        let snapshot = snapshot_at(Reaction::Waving, 1_000);
        let now = 1_000 + 10_000;
        assert_eq!(
            (snapshot.sprite_state, now - snapshot.sprite_started_at_ms),
            (SpriteState::Waving, 10_000)
        );
        assert_eq!(next_repaint_ms(now, &snapshot, None, false), 2_000);
    }

    #[test]
    fn reduced_motion_drops_sprite_cadence() {
        let snapshot = snapshot_at(Reaction::Working, 1_000);
        // No deadline → the cap governs; the sprite term is gone.
        assert_eq!(next_repaint_ms(1_000, &snapshot, None, true), 2_000);
        // A bubble end still drives the repaint.
        assert_eq!(next_repaint_ms(1_000, &snapshot, Some(1_500), true), 500);
        // Without the flag the same call returns the 136 ms cadence.
        assert_eq!(next_repaint_ms(1_000, &snapshot, None, false), 136);
    }

    #[test]
    fn huge_phase_never_panics_or_wraps() {
        let snapshot = snapshot_at(Reaction::Idle, 0);
        // now_ms far past the anchor: phase wraps mod 2³², and the wait
        // still never exceeds one idle frame duration.
        let now = u64::from(u32::MAX) + 123;
        let next = next_repaint_ms(now, &snapshot, None, false);
        assert!((1..=916).contains(&next), "idle wait {next}");
    }

    #[test]
    fn fresh_core_with_epoch_clock_has_normal_idle_cadence() {
        // Plan-06 smoke regression: a fresh core anchors its idle loop at
        // t = 0, but the render loop's clock is epoch milliseconds
        // (~1.8e12). The phase must wrap mod 2³², not saturate — the
        // saturating variant pinned the phase at u32::MAX and scheduled a
        // CONSTANT 69 ms repaint (a ~14/s storm instead of ~1.1/s).
        let snapshot = snapshot_at(Reaction::Idle, 0);
        // Exactly on a 2³² multiple: phase 0 → a full frame ahead.
        let base = u64::from(u32::MAX) + 1; // 2³²
        assert_eq!(next_repaint_ms(base, &snapshot, None, false), 916);
        // Mid-frame: the remainder of the frame.
        assert_eq!(next_repaint_ms(base + 500, &snapshot, None, false), 416);
        // Sweep a whole idle cycle: waits always one frame or less, and
        // they sum to 6 × 916 = 5_496 ms of phase (the schedule tracks
        // real time, not a stuck phase; 5_500/6 rounds down to 916).
        let mut total = 0u64;
        let mut now = base;
        for _ in 0..6 {
            let wait = next_repaint_ms(now, &snapshot, None, false);
            assert!((1..=916).contains(&wait), "wait {wait} at {now}");
            total += u64::from(wait);
            now += u64::from(wait);
        }
        assert_eq!(total, 5_496, "six frame waits cover one idle cycle");
    }
}
