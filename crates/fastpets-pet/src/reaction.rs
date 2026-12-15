//! The openpets reaction vocabulary (fastpets-local copy).
//!
//! Plan 05 will unify this with `fastpets-protocol`'s reaction type; until
//! then this enum is deliberately self-contained and uses EXACTLY the
//! openpets `allowedReactions` string values (`local-ipc-protocol.ts`).

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// A categorical pet state reported by an agent, ported verbatim from
/// openpets' `allowedReactions` (11 values).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Reaction {
    /// Explicit neutral reaction.
    Idle,
    /// Agent is reasoning or reviewing.
    Thinking,
    /// Agent is doing general tool work.
    Working,
    /// Agent is changing files.
    Editing,
    /// Agent is running a command.
    Running,
    /// Agent is running checks.
    Testing,
    /// Agent is blocked or waiting for permission.
    Waiting,
    /// Pet is greeting or getting attention.
    Waving,
    /// Task completed successfully.
    Success,
    /// Something failed.
    Error,
    /// Positive manual reaction.
    Celebrating,
}

/// Every reaction, in `allowedReactions` order.
pub const ALL_REACTIONS: [Reaction; 11] = [
    Reaction::Idle,
    Reaction::Thinking,
    Reaction::Working,
    Reaction::Editing,
    Reaction::Running,
    Reaction::Testing,
    Reaction::Waiting,
    Reaction::Waving,
    Reaction::Success,
    Reaction::Error,
    Reaction::Celebrating,
];

impl Reaction {
    /// The openpets wire string for this reaction.
    pub const fn as_str(self) -> &'static str {
        match self {
            Reaction::Idle => "idle",
            Reaction::Thinking => "thinking",
            Reaction::Working => "working",
            Reaction::Editing => "editing",
            Reaction::Running => "running",
            Reaction::Testing => "testing",
            Reaction::Waiting => "waiting",
            Reaction::Waving => "waving",
            Reaction::Success => "success",
            Reaction::Error => "error",
            Reaction::Celebrating => "celebrating",
        }
    }
}

impl fmt::Display for Reaction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Reaction {
    type Err = ParseReactionError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        ALL_REACTIONS
            .iter()
            .find(|reaction| reaction.as_str() == s)
            .copied()
            .ok_or_else(|| ParseReactionError(s.to_owned()))
    }
}

/// A string that is not one of the 11 openpets reactions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseReactionError(String);

impl fmt::Display for ParseReactionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown reaction {:?} (not in allowedReactions)", self.0)
    }
}

impl std::error::Error for ParseReactionError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reaction_strings_roundtrip() {
        for reaction in ALL_REACTIONS {
            let text = reaction.as_str();
            assert_eq!(text.parse::<Reaction>(), Ok(reaction));
            assert_eq!(reaction.to_string(), text);
        }
    }

    #[test]
    fn reaction_strings_match_openpets_allowed_reactions() {
        // Exactly the list from local-ipc-protocol.ts, in order.
        let strings: Vec<&str> = ALL_REACTIONS.iter().map(|r| r.as_str()).collect();
        assert_eq!(
            strings,
            vec![
                "idle",
                "thinking",
                "working",
                "editing",
                "running",
                "testing",
                "waiting",
                "waving",
                "success",
                "error",
                "celebrating",
            ]
        );
    }

    #[test]
    fn reaction_rejects_unknown_strings() {
        assert!("IDLE".parse::<Reaction>().is_err());
        assert!("run".parse::<Reaction>().is_err());
        assert!("".parse::<Reaction>().is_err());
        assert!("celebrating ".parse::<Reaction>().is_err());
    }

    #[test]
    fn reaction_serde_uses_lowercase_strings() {
        assert_eq!(
            serde_json::to_string(&Reaction::Celebrating).unwrap(),
            "\"celebrating\""
        );
        assert_eq!(
            serde_json::to_string(&Reaction::Error).unwrap(),
            "\"error\""
        );
        let reaction: Reaction = serde_json::from_str("\"waiting\"").unwrap();
        assert_eq!(reaction, Reaction::Waiting);
        assert!(serde_json::from_str::<Reaction>("\"Working\"").is_err());
    }
}
