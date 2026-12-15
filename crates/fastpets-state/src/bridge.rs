//! protocol ↔ pet bridge: reactions and session statuses.
//!
//! `fastpets-protocol` owns the canonical wire enums; `fastpets-pet` keeps
//! its own self-contained reaction copy (a deliberate scaffold-time
//! stopgap) so it stays dependency-free, and `fastpets-state` keeps a
//! session-status copy so it never depends on the protocol crate. This
//! module maps between them — free functions because the orphan rule
//! forbids a third crate from implementing `From` for either foreign
//! type. The reaction mapping is the identity on the 11 openpets
//! `allowedReactions` values (both enums use exactly the same wire
//! strings, pinned by the exhaustive test below); the session-status
//! mapping is the identity on the four plan-10 wire values.

use fastpets_pet::Reaction as PetReaction;
use fastpets_protocol::Reaction as ProtocolReaction;
use fastpets_protocol::SessionStatus as ProtocolSessionStatus;

use crate::model::SessionStatus;

/// Map a wire (protocol) reaction onto the fastpets-pet reaction the
/// state machine and sprite tables use.
pub fn pet_reaction(reaction: ProtocolReaction) -> PetReaction {
    match reaction {
        ProtocolReaction::Idle => PetReaction::Idle,
        ProtocolReaction::Thinking => PetReaction::Thinking,
        ProtocolReaction::Working => PetReaction::Working,
        ProtocolReaction::Editing => PetReaction::Editing,
        ProtocolReaction::Running => PetReaction::Running,
        ProtocolReaction::Testing => PetReaction::Testing,
        ProtocolReaction::Waiting => PetReaction::Waiting,
        ProtocolReaction::Waving => PetReaction::Waving,
        ProtocolReaction::Success => PetReaction::Success,
        ProtocolReaction::Error => PetReaction::Error,
        ProtocolReaction::Celebrating => PetReaction::Celebrating,
    }
}

/// Map a state-machine (fastpets-pet) reaction back onto the wire enum.
pub fn protocol_reaction(reaction: PetReaction) -> ProtocolReaction {
    match reaction {
        PetReaction::Idle => ProtocolReaction::Idle,
        PetReaction::Thinking => ProtocolReaction::Thinking,
        PetReaction::Working => ProtocolReaction::Working,
        PetReaction::Editing => ProtocolReaction::Editing,
        PetReaction::Running => ProtocolReaction::Running,
        PetReaction::Testing => ProtocolReaction::Testing,
        PetReaction::Waiting => ProtocolReaction::Waiting,
        PetReaction::Waving => ProtocolReaction::Waving,
        PetReaction::Success => ProtocolReaction::Success,
        PetReaction::Error => ProtocolReaction::Error,
        PetReaction::Celebrating => ProtocolReaction::Celebrating,
    }
}

/// Map a wire (protocol) session status onto the state machine's copy.
pub fn pet_session_status(status: ProtocolSessionStatus) -> SessionStatus {
    match status {
        ProtocolSessionStatus::Running => SessionStatus::Running,
        ProtocolSessionStatus::Blocked => SessionStatus::Blocked,
        ProtocolSessionStatus::Completed => SessionStatus::Completed,
        ProtocolSessionStatus::Idle => SessionStatus::Idle,
    }
}

/// Map a state-machine session status back onto the wire enum.
pub fn protocol_session_status(status: SessionStatus) -> ProtocolSessionStatus {
    match status {
        SessionStatus::Running => ProtocolSessionStatus::Running,
        SessionStatus::Blocked => ProtocolSessionStatus::Blocked,
        SessionStatus::Completed => ProtocolSessionStatus::Completed,
        SessionStatus::Idle => ProtocolSessionStatus::Idle,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plan test 12 — all 11 variants map to the same openpets wire
    /// string in both enums (exhaustive, order-checked, roundtrip).
    #[test]
    fn all_variants_map_to_the_same_openpets_string() {
        assert_eq!(
            fastpets_protocol::ALL_REACTIONS.len(),
            fastpets_pet::ALL_REACTIONS.len(),
            "both vocabularies have 11 reactions"
        );
        for (wire, pet) in fastpets_protocol::ALL_REACTIONS
            .iter()
            .zip(fastpets_pet::ALL_REACTIONS.iter())
        {
            assert_eq!(
                pet_reaction(*wire).as_str(),
                wire.as_str(),
                "protocol {:?} must keep its wire string",
                wire
            );
            assert_eq!(
                protocol_reaction(*pet).as_str(),
                pet.as_str(),
                "pet {:?} must keep its wire string",
                pet
            );
            // Roundtrip both ways.
            assert_eq!(protocol_reaction(pet_reaction(*wire)), *wire);
            assert_eq!(pet_reaction(protocol_reaction(*pet)), *pet);
        }
    }

    /// Plan 10 — all four session statuses map to the same wire string in
    /// both enums (exhaustive, roundtrip).
    #[test]
    fn all_session_statuses_map_to_the_same_wire_string() {
        for wire in fastpets_protocol::SessionStatus::ALL {
            assert_eq!(
                protocol_session_status(pet_session_status(wire)).as_str(),
                wire.as_str(),
                "protocol {:?} must keep its wire string",
                wire
            );
            assert_eq!(
                pet_session_status(protocol_session_status(pet_session_status(wire))),
                pet_session_status(wire)
            );
        }
        // Roundtrip both ways, explicitly.
        for status in [
            SessionStatus::Running,
            SessionStatus::Blocked,
            SessionStatus::Completed,
            SessionStatus::Idle,
        ] {
            assert_eq!(pet_session_status(protocol_session_status(status)), status);
        }
    }
}
