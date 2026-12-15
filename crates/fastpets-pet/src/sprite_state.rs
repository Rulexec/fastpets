//! Sprite states: the openpets `defaultPetSprite.states` table (ported
//! verbatim from `reaction-animation-mapping.ts`), the reaction→state
//! mapping, and the pure frame-timing math.
//!
//! fastpets-local `SpriteState` (kebab-case wire strings, exactly the
//! openpets `UniversalSpriteState` values); plan 05 will unify enum owners.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::reaction::Reaction;

/// A sprite animation row in the atlas (openpets `UniversalSpriteState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SpriteState {
    /// Row 0 — neutral breathing loop.
    Idle,
    /// Row 1 — directional run (never selected by fastpets; no roaming).
    RunningRight,
    /// Row 2 — directional run (never selected by fastpets; no roaming).
    RunningLeft,
    /// Row 3 — greeting/attention one-shot.
    Waving,
    /// Row 4 — success/celebration one-shot.
    Jumping,
    /// Row 5 — error one-shot.
    Failed,
    /// Row 6 — blocked/testing loop.
    Waiting,
    /// Row 7 — active work loop.
    Running,
    /// Row 8 — thinking/reviewing loop.
    Review,
}

/// Every sprite state, in row order.
pub const ALL_SPRITE_STATES: [SpriteState; 9] = [
    SpriteState::Idle,
    SpriteState::RunningRight,
    SpriteState::RunningLeft,
    SpriteState::Waving,
    SpriteState::Jumping,
    SpriteState::Failed,
    SpriteState::Waiting,
    SpriteState::Running,
    SpriteState::Review,
];

impl SpriteState {
    /// The openpets string for this state (kebab-case).
    pub const fn as_str(self) -> &'static str {
        match self {
            SpriteState::Idle => "idle",
            SpriteState::RunningRight => "running-right",
            SpriteState::RunningLeft => "running-left",
            SpriteState::Waving => "waving",
            SpriteState::Jumping => "jumping",
            SpriteState::Failed => "failed",
            SpriteState::Waiting => "waiting",
            SpriteState::Running => "running",
            SpriteState::Review => "review",
        }
    }

    /// Whether this is one of the two directional run rows.
    pub const fn is_directional(self) -> bool {
        matches!(self, SpriteState::RunningRight | SpriteState::RunningLeft)
    }
}

impl fmt::Display for SpriteState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SpriteState {
    type Err = ParseSpriteStateError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        ALL_SPRITE_STATES
            .iter()
            .find(|state| state.as_str() == s)
            .copied()
            .ok_or_else(|| ParseSpriteStateError(s.to_owned()))
    }
}

/// A string that is not one of the nine sprite states.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseSpriteStateError(String);

impl fmt::Display for ParseSpriteStateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown sprite state {:?}", self.0)
    }
}

impl std::error::Error for ParseSpriteStateError {}

/// How many rounds an animation plays (openpets `iterations` field; a
/// missing field means `"infinite"` per `isLoopingSpriteState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Iterations {
    /// Loop forever.
    Infinite,
    /// Play exactly `n` rounds, then park on the last frame.
    Times(u32),
}

/// One row of the sprite state table (openpets `SpriteStateDefinition`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpriteStateDef {
    /// Atlas row the animation lives in.
    pub row: u32,
    /// Number of frame columns the animation uses.
    pub frames: u32,
    /// Duration of one round, in milliseconds.
    pub duration_ms: u32,
    /// Rounds per activation.
    pub iterations: Iterations,
}

/// The default sprite state table, ported verbatim from openpets
/// `defaultPetSprite.states` (with the default 1010 ms waiting cycle from
/// `defaultWaitingAnimationDurationMs`).
///
/// The directional rows carry no `iterations` field in openpets, which its
/// `isLoopingSpriteState` reads as infinite; they are encoded here as
/// [`Iterations::Infinite`] to match, and are never selected by fastpets
/// (no roaming) — see [`frame_column_for_state`].
pub fn sprite_state_def(state: SpriteState) -> SpriteStateDef {
    match state {
        SpriteState::Idle => SpriteStateDef {
            row: 0,
            frames: 6,
            duration_ms: 5500,
            iterations: Iterations::Infinite,
        },
        SpriteState::RunningRight => SpriteStateDef {
            row: 1,
            frames: 8,
            duration_ms: 1060,
            iterations: Iterations::Infinite,
        },
        SpriteState::RunningLeft => SpriteStateDef {
            row: 2,
            frames: 8,
            duration_ms: 1060,
            iterations: Iterations::Infinite,
        },
        SpriteState::Waving => SpriteStateDef {
            row: 3,
            frames: 4,
            duration_ms: 700,
            iterations: Iterations::Times(2),
        },
        SpriteState::Jumping => SpriteStateDef {
            row: 4,
            frames: 5,
            duration_ms: 840,
            iterations: Iterations::Times(2),
        },
        SpriteState::Failed => SpriteStateDef {
            row: 5,
            frames: 8,
            duration_ms: 1220,
            iterations: Iterations::Times(2),
        },
        SpriteState::Waiting => SpriteStateDef {
            row: 6,
            frames: 6,
            duration_ms: 1010,
            iterations: Iterations::Infinite,
        },
        SpriteState::Running => SpriteStateDef {
            row: 7,
            frames: 6,
            duration_ms: 820,
            iterations: Iterations::Infinite,
        },
        SpriteState::Review => SpriteStateDef {
            row: 8,
            frames: 6,
            duration_ms: 1030,
            iterations: Iterations::Infinite,
        },
    }
}

/// Whether a state loops forever — port of openpets `isLoopingSpriteState`,
/// derived from the table's `iterations` (never a second hardcoded list).
pub fn is_looping(state: SpriteState) -> bool {
    matches!(sprite_state_def(state).iterations, Iterations::Infinite)
}

/// The default reaction → sprite state mapping, ported verbatim from
/// openpets `defaultReactionToSpriteState`.
pub fn sprite_state_for_reaction(reaction: Reaction) -> SpriteState {
    match reaction {
        Reaction::Idle => SpriteState::Idle,
        Reaction::Thinking => SpriteState::Review,
        Reaction::Working => SpriteState::Running,
        Reaction::Editing => SpriteState::Running,
        Reaction::Running => SpriteState::Running,
        Reaction::Testing => SpriteState::Waiting,
        Reaction::Waiting => SpriteState::Waiting,
        Reaction::Waving => SpriteState::Waving,
        Reaction::Success => SpriteState::Jumping,
        Reaction::Error => SpriteState::Failed,
        Reaction::Celebrating => SpriteState::Jumping,
    }
}

/// Column currently visible for `def` given `phase_ms` since the state
/// (re)started: `(phase_ms / frame_duration) % frames`, where
/// `frame_duration = duration_ms / frames` (integer division).
///
/// A finite animation plays its `iterations` rounds and then **parks on the
/// last frame** (`phase_ms >= duration_ms * iterations`). Note that integer
/// frame division can leave a short tail at the very end of the final round
/// where the wrapped first column shows for a few ms before parking (e.g.
/// `failed`: 2 × 1220 ms = 2440 ms, but 16 × 152 ms = 2432 ms, so columns
/// 2432..=2439 ms resolve to column 0); this is the deliberate convention.
pub fn frame_column(def: &SpriteStateDef, phase_ms: u32) -> u32 {
    let finished = matches!(def.iterations, Iterations::Times(_)) && phase_ms >= animation_ms(def);
    if finished {
        return def.frames - 1;
    }
    let frame_duration = def.duration_ms / def.frames;
    (phase_ms / frame_duration) % def.frames
}

/// Milliseconds from `phase_ms` until the next frame column change
/// (`None` once a finite animation has fully finished, i.e.
/// `phase_ms >= animation_ms`; infinite animations always return `Some`).
///
/// At an exact frame boundary the column has already advanced, so the next
/// change is one full frame duration away.
pub fn ms_to_next_frame(def: &SpriteStateDef, phase_ms: u32) -> Option<u32> {
    let finished = matches!(def.iterations, Iterations::Times(_)) && phase_ms >= animation_ms(def);
    if finished {
        return None;
    }
    let frame_duration = u64::from(def.duration_ms / def.frames);
    let phase = u64::from(phase_ms);
    // (into + 1) * frame_duration can exceed u32 range, but the difference
    // from phase never does (it is <= frame_duration), so compute in u64.
    let next_boundary = (phase / frame_duration + 1) * frame_duration;
    u32::try_from(next_boundary - phase).ok()
}

/// Total on-screen lifetime of a finite animation in ms
/// (`duration_ms * iterations`); [`Iterations::Infinite`] maps to
/// [`u32::MAX`] (it never ends).
pub fn animation_ms(def: &SpriteStateDef) -> u32 {
    match def.iterations {
        Iterations::Infinite => u32::MAX,
        Iterations::Times(rounds) => def.duration_ms.saturating_mul(rounds),
    }
}

/// Convenience wrapper: the visible column for a [`SpriteState`] at
/// `phase_ms`.
///
/// The directional run rows exist for atlas-table completeness only —
/// fastpets has no roaming and never selects them, so requesting one here
/// trips a debug assertion.
pub fn frame_column_for_state(state: SpriteState, phase_ms: u32) -> u32 {
    debug_assert!(
        !state.is_directional(),
        "directional sprite states are never selected by fastpets"
    );
    frame_column(&sprite_state_def(state), phase_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sprite_state_strings_roundtrip() {
        for state in ALL_SPRITE_STATES {
            assert_eq!(state.as_str().parse::<SpriteState>(), Ok(state));
        }
    }

    #[test]
    fn sprite_state_strings_match_openpets() {
        let strings: Vec<&str> = ALL_SPRITE_STATES.iter().map(|s| s.as_str()).collect();
        assert_eq!(
            strings,
            vec![
                "idle",
                "running-right",
                "running-left",
                "waving",
                "jumping",
                "failed",
                "waiting",
                "running",
                "review",
            ]
        );
        assert!("Idle".parse::<SpriteState>().is_err());
        assert!("runningright".parse::<SpriteState>().is_err());
    }

    #[test]
    fn table_matches_openpets_default_pet_sprite() {
        // (state, row, frames, duration_ms, iterations) — verbatim port of
        // defaultPetSprite.states with defaultWaitingAnimationDurationMs.
        let expected: [(SpriteState, u32, u32, u32, Iterations); 9] = [
            (SpriteState::Idle, 0, 6, 5500, Iterations::Infinite),
            (SpriteState::RunningRight, 1, 8, 1060, Iterations::Infinite),
            (SpriteState::RunningLeft, 2, 8, 1060, Iterations::Infinite),
            (SpriteState::Waving, 3, 4, 700, Iterations::Times(2)),
            (SpriteState::Jumping, 4, 5, 840, Iterations::Times(2)),
            (SpriteState::Failed, 5, 8, 1220, Iterations::Times(2)),
            (SpriteState::Waiting, 6, 6, 1010, Iterations::Infinite),
            (SpriteState::Running, 7, 6, 820, Iterations::Infinite),
            (SpriteState::Review, 8, 6, 1030, Iterations::Infinite),
        ];
        for (state, row, frames, duration_ms, iterations) in expected {
            let def = sprite_state_def(state);
            assert_eq!(def.row, row, "row for {state}");
            assert_eq!(def.frames, frames, "frames for {state}");
            assert_eq!(def.duration_ms, duration_ms, "duration for {state}");
            assert_eq!(def.iterations, iterations, "iterations for {state}");
            assert!(def.frames >= 4 && def.frames <= 8);
        }
    }

    #[test]
    fn looping_classification_derives_from_iterations() {
        let looping = [
            SpriteState::Idle,
            SpriteState::RunningRight,
            SpriteState::RunningLeft,
            SpriteState::Waiting,
            SpriteState::Running,
            SpriteState::Review,
        ];
        let one_shot = [
            SpriteState::Waving,
            SpriteState::Jumping,
            SpriteState::Failed,
        ];
        for state in ALL_SPRITE_STATES {
            let want = looping.contains(&state);
            assert_eq!(
                is_looping(state),
                want,
                "is_looping({state}) should be {want}"
            );
            assert_eq!(
                one_shot.contains(&state),
                !want,
                "one-shot set disagrees for {state}"
            );
        }
    }

    #[test]
    fn reaction_mapping_matches_openpets() {
        let expected = [
            (Reaction::Idle, SpriteState::Idle),
            (Reaction::Thinking, SpriteState::Review),
            (Reaction::Working, SpriteState::Running),
            (Reaction::Editing, SpriteState::Running),
            (Reaction::Running, SpriteState::Running),
            (Reaction::Testing, SpriteState::Waiting),
            (Reaction::Waiting, SpriteState::Waiting),
            (Reaction::Waving, SpriteState::Waving),
            (Reaction::Success, SpriteState::Jumping),
            (Reaction::Error, SpriteState::Failed),
            (Reaction::Celebrating, SpriteState::Jumping),
        ];
        for (reaction, state) in expected {
            assert_eq!(sprite_state_for_reaction(reaction), state);
            // Mapped state is never directional (fastpets has no roaming).
            assert!(!state.is_directional());
            // One-shot reactions map to finite animations, looping ones to
            // infinite ones — the `resolveEffectiveSpriteState` contract.
            assert_eq!(is_looping(state), is_looping_reaction(reaction));
        }
    }

    fn is_looping_reaction(reaction: Reaction) -> bool {
        // Looping reactions per openpets resolveEffectiveSpriteState: idle
        // plus every busy badge state; one-shots are waving/success/error/
        // celebrating.
        !matches!(
            reaction,
            Reaction::Waving | Reaction::Success | Reaction::Error | Reaction::Celebrating
        )
    }

    #[test]
    fn animation_ms_values() {
        let cases = [
            (SpriteState::Idle, u32::MAX),
            (SpriteState::RunningRight, u32::MAX),
            (SpriteState::RunningLeft, u32::MAX),
            (SpriteState::Waving, 1400),
            (SpriteState::Jumping, 1680),
            (SpriteState::Failed, 2440),
            (SpriteState::Waiting, u32::MAX),
            (SpriteState::Running, u32::MAX),
            (SpriteState::Review, u32::MAX),
        ];
        for (state, want) in cases {
            let def = sprite_state_def(state);
            assert_eq!(animation_ms(&def), want, "animation_ms for {state}");
        }
    }

    #[test]
    fn frame_math_idle() {
        // frames 6, frame duration 5500/6 = 916, infinite.
        let def = sprite_state_def(SpriteState::Idle);
        let cases: [(u32, u32, Option<u32>); 10] = [
            (0, 0, Some(916)), // start
            (1, 0, Some(915)),
            (915, 0, Some(1)),   // last ms of frame 0
            (916, 1, Some(916)), // exact boundary: full frame ahead
            (917, 1, Some(915)),
            (1832, 2, Some(916)), // 2*916 boundary
            (2748, 3, Some(916)), // mid animation
            (4580, 5, Some(916)), // last frame start (5*916)
            (5496, 0, Some(916)), // wrap (6*916)
            (5497, 0, Some(915)),
        ];
        run_frame_cases(&def, &cases);
    }

    #[test]
    fn frame_math_directional_rows() {
        // frames 8, frame duration 1060/8 = 132, infinite (never selected,
        // but the pure math still applies to the raw def).
        for state in [SpriteState::RunningRight, SpriteState::RunningLeft] {
            let def = sprite_state_def(state);
            let cases: [(u32, u32, Option<u32>); 7] = [
                (0, 0, Some(132)),
                (131, 0, Some(1)),
                (132, 1, Some(132)),
                (264, 2, Some(132)),
                (924, 7, Some(132)),  // last frame start (7*132)
                (1056, 0, Some(132)), // wrap (8*132)
                (1060, 0, Some(128)), // duration boundary, wrapped column
            ];
            run_frame_cases(&def, &cases);
        }
    }

    #[test]
    fn frame_math_waving() {
        // frames 4, frame duration 700/4 = 175, 2 rounds = 1400 ms.
        let def = sprite_state_def(SpriteState::Waving);
        let cases: [(u32, u32, Option<u32>); 9] = [
            (0, 0, Some(175)),
            (174, 0, Some(1)),
            (175, 1, Some(175)),
            (525, 3, Some(175)), // last frame of round 1
            (700, 0, Some(175)), // round 2 starts, column wraps
            (1399, 3, Some(1)),  // last visible ms
            (1400, 3, None),     // finished: parked on last frame
            (1401, 3, None),
            (6000, 3, None),
        ];
        run_frame_cases(&def, &cases);
    }

    #[test]
    fn frame_math_jumping() {
        // frames 5, frame duration 840/5 = 168, 2 rounds = 1680 ms
        // (168 * 10 = 1680 exactly, no tail).
        let def = sprite_state_def(SpriteState::Jumping);
        let cases: [(u32, u32, Option<u32>); 7] = [
            (0, 0, Some(168)),
            (168, 1, Some(168)),
            (672, 4, Some(168)), // last frame start of round 1
            (840, 0, Some(168)), // round 2 starts
            (1679, 4, Some(1)),
            (1680, 4, None), // finished
            (5000, 4, None),
        ];
        run_frame_cases(&def, &cases);
    }

    #[test]
    fn frame_math_failed() {
        // frames 8, frame duration 1220/8 = 152, 2 rounds = 2440 ms.
        // 152 * 16 = 2432 < 2440: the integer-division tail of 8 ms wraps
        // back to column 0 just before parking (documented convention).
        let def = sprite_state_def(SpriteState::Failed);
        let cases: [(u32, u32, Option<u32>); 10] = [
            (0, 0, Some(152)),
            (152, 1, Some(152)),
            (1064, 7, Some(152)), // last frame start of round 1 (7*152)
            (1216, 0, Some(152)), // round 2 starts (8*152)
            (1220, 0, Some(148)), // duration boundary, into frame 8
            (2431, 7, Some(1)),
            (2432, 0, Some(152)), // tail: wrapped column 0
            (2439, 0, Some(145)), // last ms of the tail
            (2440, 7, None),      // finished: parked on last frame
            (2441, 7, None),
        ];
        run_frame_cases(&def, &cases);
    }

    #[test]
    fn frame_math_waiting() {
        // frames 6, frame duration 1010/6 = 168 (1010 = 6*168 + 2), infinite.
        let def = sprite_state_def(SpriteState::Waiting);
        let cases: [(u32, u32, Option<u32>); 6] = [
            (0, 0, Some(168)),
            (167, 0, Some(1)),
            (168, 1, Some(168)),
            (1007, 5, Some(1)),   // last ms of column 5
            (1008, 0, Some(168)), // wrap (6*168)
            (1010, 0, Some(166)), // duration boundary, wrapped column
        ];
        run_frame_cases(&def, &cases);
    }

    #[test]
    fn frame_math_running() {
        // frames 6, frame duration 820/6 = 136 (820 = 6*136 + 4), infinite.
        let def = sprite_state_def(SpriteState::Running);
        let cases: [(u32, u32, Option<u32>); 7] = [
            (0, 0, Some(136)),
            (135, 0, Some(1)),
            (136, 1, Some(136)),
            (680, 5, Some(136)), // last frame start (5*136)
            (816, 0, Some(136)), // wrap (6*136)
            (819, 0, Some(133)),
            (820, 0, Some(132)), // duration boundary, wrapped column
        ];
        run_frame_cases(&def, &cases);
    }

    #[test]
    fn frame_math_review() {
        // frames 6, frame duration 1030/6 = 171 (1030 = 6*171 + 4), infinite.
        let def = sprite_state_def(SpriteState::Review);
        let cases: [(u32, u32, Option<u32>); 6] = [
            (0, 0, Some(171)),
            (171, 1, Some(171)),
            (855, 5, Some(171)),  // last frame start (5*171)
            (1026, 0, Some(171)), // wrap (6*171)
            (1030, 0, Some(167)), // duration boundary, wrapped column
            (1196, 0, Some(1)),
        ];
        run_frame_cases(&def, &cases);
    }

    #[test]
    fn frame_math_extreme_phases_never_overflow() {
        for state in ALL_SPRITE_STATES {
            let def = sprite_state_def(state);
            let col = frame_column(&def, u32::MAX);
            assert!(col < def.frames, "column out of range for {state}");
            let next = ms_to_next_frame(&def, u32::MAX);
            match def.iterations {
                Iterations::Infinite => {
                    let next = next.unwrap_or_else(|| {
                        panic!("infinite {state} must always have a next frame")
                    });
                    let frame_duration = def.duration_ms / def.frames;
                    assert!(
                        next >= 1 && next <= frame_duration,
                        "next {next} out of range for {state}"
                    );
                }
                Iterations::Times(_) => {
                    assert_eq!(next, None, "finished {state} must have no next frame");
                }
            }
        }
    }

    #[test]
    fn frame_math_reference_cadences() {
        // Plan: Idle ≈ 1.09 fps, Running ≈ 7.3, Waiting ≈ 5.9, Review ≈ 5.8.
        let fps = |state: SpriteState| {
            let def = sprite_state_def(state);
            1000.0 / f64::from(def.duration_ms / def.frames)
        };
        assert!((fps(SpriteState::Idle) - 1.09).abs() < 0.01);
        assert!((fps(SpriteState::Running) - 7.35).abs() < 0.06);
        assert!((fps(SpriteState::Waiting) - 5.95).abs() < 0.06);
        assert!((fps(SpriteState::Review) - 5.85).abs() < 0.06);
    }

    #[test]
    fn frame_column_for_state_rejects_directional_in_debug() {
        // Non-directional states pass through to the table.
        assert_eq!(frame_column_for_state(SpriteState::Idle, 0), 0);
        // Directional states are flagged by is_directional(); the helper's
        // debug_assert is exercised implicitly by every caller being a
        // reaction mapping (never directional).
        assert!(SpriteState::RunningRight.is_directional());
        assert!(SpriteState::RunningLeft.is_directional());
        assert!(!SpriteState::Idle.is_directional());
    }

    /// Runs `(phase, expected column, expected ms-to-next)` cases.
    fn run_frame_cases(def: &SpriteStateDef, cases: &[(u32, u32, Option<u32>)]) {
        for &(phase, want_col, want_next) in cases {
            assert_eq!(
                frame_column(def, phase),
                want_col,
                "frame_column at phase {phase} for {def:?}"
            );
            assert_eq!(
                ms_to_next_frame(def, phase),
                want_next,
                "ms_to_next_frame at phase {phase} for {def:?}"
            );
        }
    }
}
