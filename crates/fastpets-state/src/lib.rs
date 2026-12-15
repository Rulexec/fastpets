//! The plan 05 state model: pet state that **persists until a client
//! changes it** — no transient expiry, no badge expiry, therefore no
//! heartbeat/retrigger. Bubbles (and one-shot flourishes) are the only
//! things that auto-hide. Plan 10 adds the per-provider session store
//! (see [`PetCommand::SetSessions`]).
//!
//! - [`PetCore`] is the pure state machine: all time arrives as an
//!   injected `now_ms: u64` — this crate never reads a clock (only the
//!   bin's ticker/renderer adapters do), which makes every behavior
//!   deterministic and testable.
//! - [`PetHandle`] wraps the core for sharing: server threads `apply`,
//!   the renderer/headless ticker `advance_and_snapshot`, `status` reads
//!   the last published snapshot lock-free.
//! - [`pet_reaction`]/[`protocol_reaction`] (and the session-status pair)
//!   bridge the canonical wire enums ([`fastpets_protocol::Reaction`])
//!   and fastpets-pet's self-contained copies; [`Reaction`] is
//!   re-exported here as the state machine's vocabulary.

mod bridge;
mod handle;
mod model;

pub use bridge::{pet_reaction, pet_session_status, protocol_reaction, protocol_session_status};
pub use handle::PetHandle;
pub use model::{
    ApplyOutcome, BUBBLE_BASE_MS, BUBBLE_MAX_MS, BUBBLE_PER_CHAR_MS, BUBBLE_SUCCESS_ERROR_BASE_MS,
    Bubble, ONE_SHOT_PILL_MS, Overlay, PetCommand, PetCore, PetSnapshot, SessionReport,
    SessionStatus, SessionTally, Transition, bubble_duration_ms, is_one_shot, session_mood,
    status_label,
};
// The state machine's reaction vocabulary is fastpets-pet's (the sprite
// tables speak it); the bridge converts from/to the protocol wire enum.
pub use fastpets_pet::Reaction;

#[cfg(test)]
mod tests {
    #[test]
    fn smoke() {
        assert_eq!(env!("CARGO_PKG_NAME"), "fastpets-state");
    }
}
