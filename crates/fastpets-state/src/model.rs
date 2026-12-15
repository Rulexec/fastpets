//! The pet state model (plan 05): a persistent reaction that changes ONLY
//! when a client changes it, a temporary one-shot overlay on top, and a
//! say bubble. This is the openpets presentation port with the transient
//! expiries deleted — there is no 4 s transient TTL and no 120 s badge
//! TTL anywhere; [`PetCore::advance`] is the only thing that ever drops
//! state, and it can only drop overlays and bubbles, never `persistent`.
//!
//! Plan 10 adds the session store: `sessions.report` replaces one
//! provider's set of sessions, the mood aggregates over ALL providers,
//! and — once any report arrived — looping reacts no longer drive the
//! mood (a notice bubble says so). `SetSessions` is a regular apply
//! variant, not a side channel: `persistent` still changes only inside
//! [`PetCore::apply`].
//!
//! All time is an injected `now_ms: u64`; the crate reads no clock. See
//! [`PetHandle`](crate::PetHandle) for the shared, thread-safe wrapper.

use fastpets_pet::Reaction;
use fastpets_pet::{
    SpriteState, animation_ms, is_looping, sprite_state_def, sprite_state_for_reaction,
};

/// How long a one-shot's status pill stays up (openpets' normal badge
/// TTL, kept for overlays only).
pub const ONE_SHOT_PILL_MS: u64 = 4_000;

/// Bubble base duration in ms (openpets `pet-transient-policy.ts`).
pub const BUBBLE_BASE_MS: u32 = 4_000;
/// Bubble base duration for success/error reactions in ms.
pub const BUBBLE_SUCCESS_ERROR_BASE_MS: u32 = 5_000;
/// Bubble duration added per Unicode scalar of message text, in ms.
pub const BUBBLE_PER_CHAR_MS: u32 = 70;
/// Bubble duration cap in ms.
pub const BUBBLE_MAX_MS: u32 = 12_000;

/// A command from a client, in openpets `allowedReactions` terms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PetCommand {
    /// Set the persistent reaction (looping) or trigger a one-shot
    /// overlay (waving/success/error/celebrating).
    React {
        /// The requested reaction.
        reaction: Reaction,
    },
    /// Show a bubble; optionally runs the React rules first when a
    /// reaction is supplied. A new bubble replaces the previous one.
    Say {
        /// Bubble text (validated upstream: 1..=160 chars, no controls).
        message: String,
        /// Optional reaction applied before the bubble appears.
        reaction: Option<Reaction>,
    },
    /// Replace one provider's session set (plan 10). `sessions` rows
    /// carry the provider name; [`PetCore::apply`] re-asserts it from the
    /// command's `provider` (the bridge sets both to the same value, the
    /// normalization keeps the canonical store consistent regardless).
    SetSessions {
        /// The provider this report replaces (other providers keep
        /// theirs).
        provider: String,
        /// The provider's FULL session set; an empty vec clears it.
        sessions: Vec<SessionReport>,
    },
}

/// A session's work status, the state-machine copy of the wire enum (the
/// bridge maps between the two; agterm's `active` arrives as `running`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SessionStatus {
    Running,
    Blocked,
    Completed,
    Idle,
}

/// One stored session row: which provider reported it, its client-side
/// id, and its status. The canonical store sorts by `(provider, id)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionReport {
    pub provider: String,
    pub id: String,
    pub status: SessionStatus,
}

/// Counts over ALL providers' stored sessions (for the `status` wire
/// extension and `sessions.report` results).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionTally {
    /// Distinct providers with at least one stored session.
    pub providers: u32,
    pub running: u32,
    pub blocked: u32,
    pub completed: u32,
    pub idle: u32,
}

/// A one-shot reaction sitting on top of the persistent one. Temporary by
/// definition: dropped by [`PetCore::advance`] once the pill TTL passes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Overlay {
    /// The one-shot reaction (waving/success/error/celebrating).
    pub reaction: Reaction,
    /// When the overlay started (phase anchor + pill start).
    pub started_at_ms: u64,
    /// When the overlay's finite animation ends
    /// (`started_at_ms + animation_ms`, from the sprite table); after
    /// this the sprite falls back to the persistent reaction's loop.
    pub anim_until_ms: u64,
    /// When the overlay (pill + all) is dropped: `started_at_ms + 4000`.
    pub pill_until_ms: u64,
}

/// The say popup. The only thing besides overlays that auto-hides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bubble {
    /// Bubble text.
    pub message: String,
    /// When the bubble appeared.
    pub started_at_ms: u64,
    /// How long it stays (see [`bubble_duration_ms`]).
    pub duration_ms: u32,
}

/// What a command did, for logging and tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ApplyOutcome {
    /// True when `persistent`/`persistent_since_ms` were written (a
    /// looping react that changed state or superseded an overlay).
    /// False for the phase-preserving no-op and for one-shots.
    pub persistent_changed: bool,
    /// True when a one-shot overlay was (re)started.
    pub overlay_started: bool,
    /// True when a bubble was (re)placed.
    pub bubble_shown: bool,
}

/// State-change events returned by [`PetCore::advance`] for logging.
/// There is deliberately no variant for the persistent reaction: it never
/// expires.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transition {
    /// A one-shot overlay was dropped (pill TTL reached).
    OverlayExpired {
        /// Which overlay reaction ended.
        reaction: Reaction,
    },
    /// The say bubble was dropped (its duration elapsed).
    BubbleExpired,
}

/// A pure derivation of the current state at `now_ms`, for the status API
/// and the renderer. Cheap to compute; carries no behavior.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PetSnapshot {
    /// The reaction the user sees: the overlay's while the overlay is
    /// active, else the persistent one. This is `state.reaction` on the
    /// wire.
    pub reaction: Reaction,
    /// Which sprite row to draw.
    pub sprite_state: SpriteState,
    /// Phase anchor for `sprite_state` (the animation's start time); the
    /// renderer computes the frame column from `now_ms - sprite_started_at_ms`.
    /// After a one-shot's animation ends this is the PERSISTENT reaction's
    /// original anchor — the loop's phase never resets.
    pub sprite_started_at_ms: u64,
    /// Status pill label, `None` for idle. Always `status_label(reaction)`.
    pub pill_label: Option<&'static str>,
    /// Bubble text if a bubble is showing, else `None`.
    pub bubble_message: Option<String>,
    /// Whether a renderer/window is presenting the pet (headless → false).
    pub visible: bool,
    /// Plan 10: true once any `sessions.report` arrived (sessions mode);
    /// a restart is the only way back to false.
    pub sessions_mode: bool,
    /// Plan 10: running sessions over ALL providers (the caffeinate
    /// condition input). Both new fields take part in equality, so a
    /// change publishes a fresh snapshot.
    pub running_sessions: u32,
}

/// The pure state machine. No clocks, no threads, no I/O — deterministic
/// and unit-testable. Wrap in [`PetHandle`](crate::PetHandle) to share it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PetCore {
    /// Current looping reaction; changed ONLY by [`PetCore::apply`].
    persistent: Reaction,
    /// When `persistent` was set — the animation phase anchor. Re-sending
    /// the same reaction must NOT move this.
    persistent_since_ms: u64,
    /// Active one-shot, if any.
    overlay: Option<Overlay>,
    /// Active bubble, if any.
    bubble: Option<Bubble>,
    /// Set by the renderer/headless owner; passthrough to snapshots.
    visible: bool,
    /// Plan 10: the canonical session store over ALL providers, sorted by
    /// `(provider, id)`. `None` is legacy mode (no report ever arrived);
    /// `Some` is sessions mode, even when every set is empty. A restart
    /// is the only way back to legacy mode.
    sessions: Option<Vec<SessionReport>>,
}

impl Default for PetCore {
    fn default() -> Self {
        Self::new()
    }
}

impl PetCore {
    /// A fresh core: idle since t=0, no overlay, no bubble, not visible.
    /// Tests and back-compat; the bin constructs with [`PetCore::new_at`]
    /// so the idle phase anchors at a real clock reading.
    pub fn new() -> Self {
        Self::new_at(0)
    }

    /// A fresh core anchored at `now_ms`: idle with
    /// `persistent_since_ms = now_ms`, no overlay, no bubble, not visible.
    ///
    /// Anchoring at construction (instead of the implicit t=0) removes the
    /// fresh-core epoch artifact plan 06 noted: without it, a looping
    /// state never re-anchored by a client runs its phase math on
    /// `now_ms - 0` ≈ 56 years of milliseconds, wrapping the u32 phase
    /// once per 49.7 days. With a real construction time the wrap is
    /// pushed ~49.7 days past every launch (and the renderer's
    /// wrapping-mod-2³² phase math stays as belt-and-braces).
    pub fn new_at(now_ms: u64) -> Self {
        Self {
            persistent: Reaction::Idle,
            persistent_since_ms: now_ms,
            overlay: None,
            bubble: None,
            visible: false,
            sessions: None,
        }
    }

    /// The persistent (looping) reaction.
    pub fn persistent(&self) -> Reaction {
        self.persistent
    }

    /// When the persistent reaction was set (its phase anchor).
    pub fn persistent_since_ms(&self) -> u64 {
        self.persistent_since_ms
    }

    /// Whether a renderer is presenting the pet.
    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// The `(sessions_mode, running_sessions)` projection of the session
    /// store (shared by [`PetCore::snapshot`] and the caffeinate
    /// condition): `false, 0` in legacy mode.
    fn session_projection(&self) -> (bool, u32) {
        match &self.sessions {
            None => (false, 0),
            Some(set) => (
                true,
                set.iter()
                    .filter(|row| row.status == SessionStatus::Running)
                    .count() as u32,
            ),
        }
    }

    /// Whether any `sessions.report` ever arrived (sessions mode).
    pub fn is_sessions_mode(&self) -> bool {
        self.sessions.is_some()
    }

    /// Counts over ALL providers' stored sessions; `None` in legacy mode.
    pub fn session_tally(&self) -> Option<SessionTally> {
        let set = self.sessions.as_ref()?;
        let mut tally = SessionTally::default();
        let mut providers: Vec<&str> = Vec::new();
        for row in set {
            let provider = row.provider.as_str();
            if !providers.contains(&provider) {
                providers.push(provider);
            }
            match row.status {
                SessionStatus::Running => tally.running += 1,
                SessionStatus::Blocked => tally.blocked += 1,
                SessionStatus::Completed => tally.completed += 1,
                SessionStatus::Idle => tally.idle += 1,
            }
        }
        tally.providers = u32::try_from(providers.len()).unwrap_or(u32::MAX);
        Some(tally)
    }

    /// Set renderer presence (headless: never; windowed: while the window
    /// exists). Passthrough — no state-machine effect.
    pub fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
    }

    /// Apply a client command at `now_ms`. See the plan 05 rules:
    ///
    /// - React(looping): same reaction with no overlay → no-op (the phase
    ///   anchor must not move); otherwise set persistent + anchor and
    ///   clear any overlay (a new state supersedes a stale one-shot).
    /// - React(one-shot): start/replace the overlay; persistent untouched.
    /// - Say: optionally run the React rules first, then place the bubble
    ///   (last-wins — a new bubble replaces the previous one).
    /// - SetSessions (plan 10): store the canonical set (per-provider
    ///   replace), then re-derive the mood — an unchanged mood is a no-op
    ///   for `persistent` (the anchor holds, an active overlay survives);
    ///   a changed mood behaves like a looping react.
    ///
    /// In sessions mode (any report ever arrived) looping React/Say
    /// reaction parts do NOT touch `persistent`: a looping react places
    /// the notice bubble instead, a looping say-reaction is silently
    /// skipped (the say's own message becomes the bubble). One-shots
    /// still play their overlay.
    pub fn apply(&mut self, now_ms: u64, cmd: PetCommand) -> ApplyOutcome {
        match cmd {
            PetCommand::React { reaction } => self.apply_react(now_ms, reaction),
            PetCommand::Say { message, reaction } => {
                // Sessions mode: a looping reaction part of a say is
                // ignored (no notice — the say's own message shows).
                let reaction_applies =
                    reaction.is_some_and(|r| is_one_shot(r) || self.sessions.is_none());
                let mut outcome = match reaction.filter(|_| reaction_applies) {
                    Some(reaction) => self.apply_react(now_ms, reaction),
                    None => ApplyOutcome::default(),
                };
                self.bubble = Some(Bubble {
                    duration_ms: bubble_duration_ms(&message, reaction),
                    message,
                    started_at_ms: now_ms,
                });
                outcome.bubble_shown = true;
                outcome
            }
            PetCommand::SetSessions { provider, sessions } => {
                self.apply_sessions(now_ms, provider, sessions)
            }
        }
    }

    /// The React half of [`PetCore::apply`].
    fn apply_react(&mut self, now_ms: u64, reaction: Reaction) -> ApplyOutcome {
        if is_one_shot(reaction) {
            // One-shot: (re)start the overlay. Re-applying restarts it —
            // an explicit re-trigger means the client wants the flourish
            // again. The persistent reaction is untouched.
            let def = sprite_state_def(sprite_state_for_reaction(reaction));
            self.overlay = Some(Overlay {
                reaction,
                started_at_ms: now_ms,
                anim_until_ms: now_ms.saturating_add(u64::from(animation_ms(&def))),
                pill_until_ms: now_ms.saturating_add(ONE_SHOT_PILL_MS),
            });
            ApplyOutcome {
                persistent_changed: false,
                overlay_started: true,
                bubble_shown: false,
            }
        } else if self.sessions.is_some() {
            // Sessions mode: the mood derives from the session set; a
            // looping react is ignored for `persistent` and answered with
            // the notice bubble (plan 10 decision 9). The reaction name
            // is in its wire form, so the bubble always fits the
            // say-length rules.
            let message = format!("pet.react {reaction} ignored: sessions mode is active");
            self.bubble = Some(Bubble {
                duration_ms: bubble_duration_ms(&message, None),
                message,
                started_at_ms: now_ms,
            });
            ApplyOutcome {
                persistent_changed: false,
                overlay_started: false,
                bubble_shown: true,
            }
        } else if reaction == self.persistent && self.overlay.is_none() {
            // Same looping reaction, nothing on top: a no-op. The anchor
            // must NOT move, so repeated re-sends never reset the
            // animation phase — the property that lets clients delete
            // their heartbeat re-triggers.
            ApplyOutcome::default()
        } else {
            // A looping reaction supersedes everything: new persistent,
            // new anchor, stale overlay cleared. (Also taken when the
            // reaction equals persistent but an overlay is showing — the
            // client explicitly wants out from under the one-shot.)
            self.persistent = reaction;
            self.persistent_since_ms = now_ms;
            self.overlay = None;
            ApplyOutcome {
                persistent_changed: true,
                overlay_started: false,
                bubble_shown: false,
            }
        }
    }

    /// The SetSessions half of [`PetCore::apply`] (plan 10).
    fn apply_sessions(
        &mut self,
        now_ms: u64,
        provider: String,
        mut rows: Vec<SessionReport>,
    ) -> ApplyOutcome {
        // Normalize rows onto the command's provider, then store in the
        // canonical order. The retain+append+stable-sort rewrite only
        // moves this provider's slice; other providers keep their stored
        // order and values.
        for row in &mut rows {
            row.provider = provider.clone();
        }
        match self.sessions.as_mut() {
            None => {
                rows.sort_by(|a, b| a.id.cmp(&b.id));
                self.sessions = Some(rows);
            }
            Some(set) => {
                set.retain(|row| row.provider != provider);
                set.append(&mut rows);
                set.sort_by(|a, b| {
                    (a.provider.as_str(), a.id.as_str()).cmp(&(b.provider.as_str(), b.id.as_str()))
                });
            }
        }
        // Re-derive the mood over ALL providers. Unchanged mood → no-op
        // for persistent (the anchor holds and an active overlay
        // survives — a report is a periodic fact, not an explicit user
        // intent, unlike apply_react's same-reaction-under-overlay
        // branch). Changed mood → exactly the looping-react effect.
        let mood = session_mood(self.sessions.as_deref().unwrap_or_default());
        if mood != self.persistent {
            self.persistent = mood;
            self.persistent_since_ms = now_ms;
            self.overlay = None;
            ApplyOutcome {
                persistent_changed: true,
                overlay_started: false,
                bubble_shown: false,
            }
        } else {
            ApplyOutcome::default()
        }
    }

    /// Advance to `now_ms`: drop the overlay at its pill TTL and the
    /// bubble at its end. Returns the expiry events, for logging. This is
    /// the only "timer" in the system, and it can NEVER touch
    /// `persistent` — that invariant is the point of the project.
    pub fn advance(&mut self, now_ms: u64) -> Vec<Transition> {
        let mut transitions = Vec::new();
        if let Some(overlay) = self.overlay
            && now_ms >= overlay.pill_until_ms
        {
            let reaction = overlay.reaction;
            self.overlay = None;
            transitions.push(Transition::OverlayExpired { reaction });
        }
        if let Some(bubble) = &self.bubble
            && now_ms >= bubble_end_ms(bubble)
        {
            self.bubble = None;
            transitions.push(Transition::BubbleExpired);
        }
        transitions
    }

    /// Derive what the user sees at `now_ms`. Pure: an overlay past its
    /// pill TTL or a bubble past its end is already gone here, even if
    /// [`PetCore::advance`] has not physically dropped it yet.
    pub fn snapshot(&self, now_ms: u64) -> PetSnapshot {
        let overlay = self
            .overlay
            .as_ref()
            .filter(|overlay| now_ms < overlay.pill_until_ms);

        // Effective reaction + pill: the overlay's while it is active.
        let (reaction, pill_label) = match overlay {
            Some(overlay) => (overlay.reaction, status_label(overlay.reaction)),
            None => (self.persistent, status_label(self.persistent)),
        };

        // Sprite: the overlay's only while its finite animation still
        // plays; afterwards (and always for looping reactions) the
        // persistent loop, phase-anchored at its ORIGINAL start — a
        // one-shot passing through never resets the loop's phase.
        let (sprite_state, sprite_started_at_ms) = match overlay {
            Some(overlay) if now_ms < overlay.anim_until_ms => (
                sprite_state_for_reaction(overlay.reaction),
                overlay.started_at_ms,
            ),
            _ => (
                sprite_state_for_reaction(self.persistent),
                self.persistent_since_ms,
            ),
        };

        let bubble_message = self
            .bubble
            .as_ref()
            .filter(|bubble| now_ms < bubble_end_ms(bubble))
            .map(|bubble| bubble.message.clone());

        let (sessions_mode, running_sessions) = self.session_projection();
        PetSnapshot {
            reaction,
            sprite_state,
            sprite_started_at_ms,
            pill_label,
            bubble_message,
            visible: self.visible,
            sessions_mode,
            running_sessions,
        }
    }

    /// The earliest timestamp after `now_ms` at which the visible state
    /// changes: overlay animation end (sprite visibly changes), overlay
    /// pill TTL, or bubble end — whichever comes first. `None` when
    /// steady (a looping reaction with nothing pending); the renderer
    /// then only needs to schedule sprite frames.
    pub fn next_deadline_ms(&self, now_ms: u64) -> Option<u64> {
        let mut earliest: Option<u64> = None;
        let mut consider = |deadline: u64| {
            if deadline > now_ms && earliest.is_none_or(|current| deadline < current) {
                earliest = Some(deadline);
            }
        };

        if let Some(overlay) = self
            .overlay
            .as_ref()
            .filter(|overlay| now_ms < overlay.pill_until_ms)
        {
            consider(overlay.anim_until_ms);
            consider(overlay.pill_until_ms);
        }
        if let Some(bubble) = &self.bubble {
            consider(bubble_end_ms(bubble));
        }
        earliest
    }
}

/// When a bubble ends: `started_at_ms + duration_ms` (saturating).
fn bubble_end_ms(bubble: &Bubble) -> u64 {
    bubble
        .started_at_ms
        .saturating_add(u64::from(bubble.duration_ms))
}

/// The display aggregation over ALL providers (plan 10): any `blocked` →
/// `Waiting`; else any `running` → `Working`; else `Idle`. The pet looks
/// exactly as before — only the caffeinate rule uses the extra precision.
pub fn session_mood(reports: &[SessionReport]) -> Reaction {
    if reports
        .iter()
        .any(|row| row.status == SessionStatus::Blocked)
    {
        Reaction::Waiting
    } else if reports
        .iter()
        .any(|row| row.status == SessionStatus::Running)
    {
        Reaction::Working
    } else {
        Reaction::Idle
    }
}

/// Whether a reaction is a one-shot flourish (waving, success, error,
/// celebrating). Derived from the sprite table — a reaction is one-shot
/// exactly when its sprite animation is finite — never a second
/// hardcoded list.
pub fn is_one_shot(reaction: Reaction) -> bool {
    !is_looping(sprite_state_for_reaction(reaction))
}

/// The status pill label for a reaction — port of openpets
/// `getStatusBadge` (English). `None` for idle (no pill).
pub fn status_label(reaction: Reaction) -> Option<&'static str> {
    match reaction {
        Reaction::Thinking => Some("Thinking"),
        Reaction::Working | Reaction::Running => Some("Working"),
        Reaction::Editing => Some("Editing"),
        Reaction::Testing => Some("Testing"),
        Reaction::Waiting => Some("Waiting"),
        Reaction::Success | Reaction::Celebrating => Some("Done"),
        Reaction::Error => Some("Oops"),
        Reaction::Waving => Some("Hi"),
        Reaction::Idle => None,
    }
}

/// Bubble duration policy, ported verbatim from openpets
/// `pet-transient-policy.ts`:
///
/// ```text
/// base     = 5000 if reaction ∈ {success, error} else 4000
/// duration = min(12000, max(base, char_count * 70))
/// ```
///
/// `char_count` is the Unicode scalar count (`chars().count()`), not
/// bytes.
pub fn bubble_duration_ms(message: &str, reaction: Option<Reaction>) -> u32 {
    let base = if matches!(reaction, Some(Reaction::Success | Reaction::Error)) {
        BUBBLE_SUCCESS_ERROR_BASE_MS
    } else {
        BUBBLE_BASE_MS
    };
    let by_chars = u32::try_from(message.chars().count())
        .unwrap_or(u32::MAX)
        .saturating_mul(BUBBLE_PER_CHAR_MS);
    base.max(by_chars).min(BUBBLE_MAX_MS)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY_MS: u64 = 86_400_000;

    /// Plan test 1 — persistence (the regression this project exists for):
    /// a working reaction survives a day of advancing, with pill and
    /// sprite intact and the phase anchored at the original react.
    #[test]
    fn persistent_reaction_survives_a_day() {
        let mut core = PetCore::new();
        let outcome = core.apply(
            1_000,
            PetCommand::React {
                reaction: Reaction::Working,
            },
        );
        assert_eq!(
            outcome,
            ApplyOutcome {
                persistent_changed: true,
                ..ApplyOutcome::default()
            }
        );

        let transitions = core.advance(1_000 + DAY_MS);
        assert!(transitions.is_empty(), "nothing was pending");

        let snapshot = core.snapshot(1_000 + DAY_MS);
        assert_eq!(snapshot.reaction, Reaction::Working);
        assert_eq!(snapshot.pill_label, Some("Working"));
        assert_eq!(snapshot.sprite_state, SpriteState::Running);
        assert_eq!(snapshot.sprite_started_at_ms, 1_000);
        assert!(snapshot.bubble_message.is_none());
    }

    /// Plan test 2 — idempotent react: re-sending the same looping
    /// reaction is a no-op and must NOT move the phase anchor; a re-send
    /// while an overlay shows is NOT a no-op (the overlay is superseded).
    #[test]
    fn repeated_looping_react_preserves_phase() {
        let mut core = PetCore::new();
        core.apply(
            1_000,
            PetCommand::React {
                reaction: Reaction::Working,
            },
        );

        let outcome = core.apply(
            2_000,
            PetCommand::React {
                reaction: Reaction::Working,
            },
        );
        assert_eq!(outcome, ApplyOutcome::default(), "must be a no-op");
        assert_eq!(core.persistent_since_ms, 1_000, "anchor must not move");

        // Same reaction WITH an overlay: not a no-op — anchor moves to
        // now and the overlay clears.
        core.apply(
            3_000,
            PetCommand::React {
                reaction: Reaction::Success,
            },
        );
        assert!(core.overlay.is_some());
        let outcome = core.apply(
            4_000,
            PetCommand::React {
                reaction: Reaction::Working,
            },
        );
        assert!(outcome.persistent_changed);
        assert!(core.overlay.is_none());
        assert_eq!(core.persistent_since_ms, 4_000);
    }

    /// Plan test 3 — one-shot overlay lifecycle: success over persistent
    /// working shows Jumping/Done until the animation ends, then the pill
    /// alone until +4 s, then everything returns to Running/Working with
    /// the loop's phase anchored at the ORIGINAL react time.
    #[test]
    fn one_shot_overlay_lifecycle() {
        let mut core = PetCore::new();
        core.apply(
            1_000,
            PetCommand::React {
                reaction: Reaction::Working,
            },
        );
        core.apply(
            5_000,
            PetCommand::React {
                reaction: Reaction::Success,
            },
        );

        // Overlay fresh: Jumping anchored at the overlay start.
        let snapshot = core.snapshot(5_000);
        assert_eq!(snapshot.sprite_state, SpriteState::Jumping);
        assert_eq!(snapshot.sprite_started_at_ms, 5_000);
        assert_eq!(snapshot.pill_label, Some("Done"));
        assert_eq!(snapshot.reaction, Reaction::Success);

        // Last ms of the animation (5_000 + 1_680 = 6_680): still Jumping.
        let snapshot = core.snapshot(6_679);
        assert_eq!(snapshot.sprite_state, SpriteState::Jumping);
        assert_eq!(snapshot.reaction, Reaction::Success);

        // Animation over, pill alive: sprite back to the persistent loop
        // ANCHORED AT t0 — the phase never reset — while reaction/pill
        // still report the overlay.
        let snapshot = core.snapshot(6_680);
        assert_eq!(snapshot.sprite_state, SpriteState::Running);
        assert_eq!(snapshot.sprite_started_at_ms, 1_000, "loop anchor is t0");
        assert_eq!(snapshot.pill_label, Some("Done"));
        assert_eq!(snapshot.reaction, Reaction::Success);

        // Pill TTL (5_000 + 4_000): the overlay is dropped entirely.
        let transitions = core.advance(9_000);
        assert_eq!(
            transitions,
            vec![Transition::OverlayExpired {
                reaction: Reaction::Success
            }]
        );
        let snapshot = core.snapshot(9_000);
        assert_eq!(snapshot.sprite_state, SpriteState::Running);
        assert_eq!(snapshot.sprite_started_at_ms, 1_000);
        assert_eq!(snapshot.pill_label, Some("Working"));
        assert_eq!(snapshot.reaction, Reaction::Working);
    }

    /// Plan test 4 — re-applying a one-shot restarts it; a new looping
    /// react supersedes (clears) the overlay.
    #[test]
    fn one_shot_restarts_and_is_superseded() {
        let mut core = PetCore::new();
        core.apply(
            1_000,
            PetCommand::React {
                reaction: Reaction::Success,
            },
        );
        core.apply(
            2_000,
            PetCommand::React {
                reaction: Reaction::Success,
            },
        );
        let overlay = core.overlay.expect("overlay restarted");
        assert_eq!(overlay.started_at_ms, 2_000, "clock restarted");
        assert_eq!(overlay.anim_until_ms, 2_000 + 1_680);
        assert_eq!(overlay.pill_until_ms, 2_000 + 4_000);
        assert_eq!(core.persistent, Reaction::Idle, "persistent untouched");

        // A looping react clears the overlay.
        core.apply(
            3_000,
            PetCommand::React {
                reaction: Reaction::Waiting,
            },
        );
        assert!(core.overlay.is_none());
        assert_eq!(core.persistent, Reaction::Waiting);
        assert_eq!(core.persistent_since_ms, 3_000);
    }

    /// Plan test 5 — bubble duration policy, including the Unicode scalar
    /// count (not bytes).
    #[test]
    fn bubble_duration_policy() {
        let none = None;
        assert_eq!(bubble_duration_ms("hi", none), 4_000);
        assert_eq!(bubble_duration_ms(&"x".repeat(100), none), 7_000);
        assert_eq!(bubble_duration_ms(&"x".repeat(300), none), 12_000);
        assert_eq!(
            bubble_duration_ms("!", Some(Reaction::Success)),
            5_000,
            "success base wins over 1*70"
        );
        // Scalars, not bytes: 100 two-byte chars → 100 scalars → 7_000.
        assert_eq!(bubble_duration_ms(&"é".repeat(100), none), 7_000);
        // 100 emoji = 100 scalars (400 UTF-8 bytes) → still 7_000.
        assert_eq!(bubble_duration_ms(&"🎉".repeat(100), none), 7_000);
        // Chars can also outrank the success/error base.
        assert_eq!(
            bubble_duration_ms(&"x".repeat(100), Some(Reaction::Error)),
            7_000
        );
        // Looping reactions get the plain base.
        assert_eq!(bubble_duration_ms("hi", Some(Reaction::Working)), 4_000);
    }

    /// Plan test 6 — a new bubble replaces the previous one and resets
    /// its clock; expiry happens exactly at `started + duration`.
    #[test]
    fn bubble_replace_and_expiry_boundary() {
        let mut core = PetCore::new();
        core.apply(
            1_000,
            PetCommand::Say {
                message: "first".to_owned(),
                reaction: None,
            },
        );
        core.apply(
            2_000,
            PetCommand::Say {
                message: "second".to_owned(),
                reaction: None,
            },
        );
        let bubble = core.bubble.as_ref().expect("bubble present");
        assert_eq!(bubble.message, "second", "last wins");
        assert_eq!(bubble.started_at_ms, 2_000, "clock reset");
        assert_eq!(bubble.duration_ms, 4_000);

        // duration - 1: still showing, advance keeps it.
        assert_eq!(
            core.snapshot(2_000 + 4_000 - 1).bubble_message.as_deref(),
            Some("second")
        );
        assert!(core.advance(2_000 + 4_000 - 1).is_empty());

        // Exactly started + duration: dropped.
        assert_eq!(core.advance(2_000 + 4_000), vec![Transition::BubbleExpired]);
        assert_eq!(core.snapshot(2_000 + 4_000).bubble_message, None);
    }

    /// Plan test 7 — next_deadline: the minimum of pending deadlines,
    /// `None` in the steady state, and the anim-before-pill case.
    #[test]
    fn next_deadline_is_earliest_pending() {
        let mut core = PetCore::new();
        assert_eq!(core.next_deadline_ms(0), None, "fresh core is steady");

        // Success overlay: anim (1_680 ms) ends before the pill (4_000 ms).
        core.apply(
            1_000,
            PetCommand::React {
                reaction: Reaction::Success,
            },
        );
        assert_eq!(core.next_deadline_ms(1_000), Some(1_000 + 1_680));
        // Past the animation, pill still up → pill is next.
        assert_eq!(core.next_deadline_ms(2_700), Some(1_000 + 4_000));
        // At/after the pill boundary the overlay is gone → steady again.
        assert_eq!(core.next_deadline_ms(1_000 + 4_000), None);

        // Bubble alone.
        core.apply(
            10_000,
            PetCommand::Say {
                message: "hi".to_owned(),
                reaction: None,
            },
        );
        assert_eq!(core.next_deadline_ms(10_000), Some(14_000));
        assert_eq!(core.next_deadline_ms(13_999), Some(14_000));
        assert_eq!(core.next_deadline_ms(14_000), None);

        // Overlay + bubble: the overlay's animation is earliest, and a
        // long-dead bubble contributes nothing.
        core.apply(
            20_000,
            PetCommand::React {
                reaction: Reaction::Waving,
            },
        );
        assert_eq!(core.next_deadline_ms(20_000), Some(20_000 + 1_400));
        assert_eq!(core.next_deadline_ms(20_000 + 1_400), Some(20_000 + 4_000));
    }

    /// Plan test 8 — `state.reaction` (and the pill) reflect the overlay
    /// while it is active, across all four one-shots.
    #[test]
    fn snapshot_reflects_overlay_reaction_and_pill() {
        let cases = [
            (Reaction::Success, "Done", SpriteState::Jumping),
            (Reaction::Celebrating, "Done", SpriteState::Jumping),
            (Reaction::Error, "Oops", SpriteState::Failed),
            (Reaction::Waving, "Hi", SpriteState::Waving),
        ];
        for (reaction, label, sprite) in cases {
            let mut core = PetCore::new();
            core.apply(5_000, PetCommand::React { reaction });
            let snapshot = core.snapshot(5_000);
            assert_eq!(snapshot.reaction, reaction, "effective reaction");
            assert_eq!(snapshot.pill_label, Some(label), "pill while active");
            assert_eq!(snapshot.sprite_state, sprite, "overlay sprite");
            assert_eq!(snapshot.sprite_started_at_ms, 5_000);
            assert_eq!(snapshot.pill_label, status_label(snapshot.reaction));
        }
    }

    /// Plan test 9 — say with a looping reaction: the bubble dies at its
    /// duration, the persistent reaction survives indefinitely.
    #[test]
    fn say_with_looping_reaction_outlives_bubble() {
        let mut core = PetCore::new();
        let outcome = core.apply(
            1_000,
            PetCommand::Say {
                message: "deploy finished!".to_owned(),
                reaction: Some(Reaction::Working),
            },
        );
        assert_eq!(
            outcome,
            ApplyOutcome {
                persistent_changed: true,
                bubble_shown: true,
                ..ApplyOutcome::default()
            }
        );

        let snapshot = core.snapshot(1_000);
        assert_eq!(snapshot.bubble_message.as_deref(), Some("deploy finished!"));
        assert_eq!(snapshot.reaction, Reaction::Working);

        let transitions = core.advance(1_000 + 4_000);
        assert_eq!(transitions, vec![Transition::BubbleExpired]);
        let snapshot = core.snapshot(1_000 + 4_000);
        assert_eq!(snapshot.bubble_message, None);
        assert_eq!(snapshot.reaction, Reaction::Working);
        assert_eq!(snapshot.pill_label, Some("Working"));
        assert_eq!(core.persistent_since_ms, 1_000, "anchor never moved");
    }

    /// `advance` can never touch `persistent` — pinned directly.
    #[test]
    fn advance_never_touches_persistent() {
        let mut core = PetCore::new();
        core.apply(
            7_000,
            PetCommand::Say {
                message: "everything at once".to_owned(),
                reaction: Some(Reaction::Editing),
            },
        );
        core.apply(
            7_100,
            PetCommand::React {
                reaction: Reaction::Waving,
            },
        );
        let before = (core.persistent, core.persistent_since_ms);
        let transitions = core.advance(1_000_000);
        assert_eq!(
            transitions,
            vec![
                Transition::OverlayExpired {
                    reaction: Reaction::Waving
                },
                Transition::BubbleExpired,
            ]
        );
        assert_eq!((core.persistent, core.persistent_since_ms), before);
        assert_eq!(core.snapshot(1_000_000).reaction, Reaction::Editing);
    }

    /// The label table, exhaustively (port of `getStatusBadge`).
    #[test]
    fn label_table_matches_openpets() {
        let expected = [
            (Reaction::Idle, None),
            (Reaction::Thinking, Some("Thinking")),
            (Reaction::Working, Some("Working")),
            (Reaction::Editing, Some("Editing")),
            (Reaction::Running, Some("Working")),
            (Reaction::Testing, Some("Testing")),
            (Reaction::Waiting, Some("Waiting")),
            (Reaction::Waving, Some("Hi")),
            (Reaction::Success, Some("Done")),
            (Reaction::Error, Some("Oops")),
            (Reaction::Celebrating, Some("Done")),
        ];
        assert_eq!(expected.len(), fastpets_pet::ALL_REACTIONS.len());
        for (reaction, label) in expected {
            assert_eq!(status_label(reaction), label, "label for {reaction}");
        }
    }

    /// One-shot classification is derived from the sprite table.
    #[test]
    fn one_shot_classification_derives_from_the_sprite_table() {
        for reaction in fastpets_pet::ALL_REACTIONS {
            let want = matches!(
                reaction,
                Reaction::Waving | Reaction::Success | Reaction::Error | Reaction::Celebrating
            );
            assert_eq!(is_one_shot(reaction), want, "is_one_shot({reaction})");
        }
    }

    /// `visible` is a passthrough into snapshots.
    #[test]
    fn visible_passthrough() {
        let mut core = PetCore::new();
        assert!(!core.snapshot(0).visible);
        core.set_visible(true);
        assert!(core.snapshot(0).visible);
        assert!(core.is_visible());
        core.set_visible(false);
        assert!(!core.snapshot(0).visible);
    }

    /// `new_at` anchors the idle phase at construction (plan 07): the
    /// snapshot reports the anchor immediately, `new()` keeps the t=0
    /// back-compat behavior, and a pre-anchor `snapshot` read does not
    /// move the anchor.
    #[test]
    fn new_at_anchors_the_phase_epoch() {
        let core = PetCore::new_at(1_700_000_000_000);
        assert_eq!(core.persistent(), Reaction::Idle);
        assert_eq!(core.persistent_since_ms(), 1_700_000_000_000);
        let snapshot = core.snapshot(1_700_000_000_000);
        assert_eq!(snapshot.sprite_state, SpriteState::Idle);
        assert_eq!(snapshot.sprite_started_at_ms, 1_700_000_000_000);

        // A read earlier than the anchor (clock skew / race) keeps it.
        assert_eq!(
            core.snapshot(1_700_000_000_000 - 1).sprite_started_at_ms,
            1_700_000_000_000
        );

        // Back-compat: `new()` stays anchored at t=0.
        assert_eq!(PetCore::new().persistent_since_ms(), 0);
        assert_eq!(PetCore::default().persistent_since_ms(), 0);

        // The first real react moves the anchor off the construction time.
        let mut core = PetCore::new_at(1_700_000_000_000);
        core.apply(
            1_700_000_000_500,
            PetCommand::React {
                reaction: Reaction::Working,
            },
        );
        assert_eq!(core.persistent_since_ms(), 1_700_000_000_500);
    }

    // ------------------------------------------------------------- plan 10

    /// A helper: one report row.
    fn row(provider: &str, id: &str, status: SessionStatus) -> SessionReport {
        SessionReport {
            provider: provider.to_owned(),
            id: id.to_owned(),
            status,
        }
    }

    /// A helper: apply one provider's report.
    fn report(core: &mut PetCore, now_ms: u64, provider: &str, rows: &[SessionReport]) {
        core.apply(
            now_ms,
            PetCommand::SetSessions {
                provider: provider.to_owned(),
                sessions: rows.to_vec(),
            },
        );
    }

    /// The first report enters sessions mode (even with an empty set),
    /// derives the mood, moves the anchor, and clears any overlay.
    #[test]
    fn first_report_enters_sessions_mode_and_derives_the_mood() {
        let mut core = PetCore::new();
        core.apply(
            1_000,
            PetCommand::React {
                reaction: Reaction::Working,
            },
        );
        assert!(!core.snapshot(1_100).sessions_mode);

        let outcome = core.apply(
            2_000,
            PetCommand::SetSessions {
                provider: "agterm".to_owned(),
                sessions: vec![
                    row("agterm", "s1", SessionStatus::Running),
                    row("agterm", "s2", SessionStatus::Blocked),
                ],
            },
        );
        assert!(outcome.persistent_changed);
        assert_eq!(core.persistent(), Reaction::Waiting, "blocked wins");
        assert_eq!(core.persistent_since_ms(), 2_000, "anchor moved");
        let snapshot = core.snapshot(2_000);
        assert!(snapshot.sessions_mode);
        assert_eq!(snapshot.running_sessions, 1);
        assert_eq!(snapshot.reaction, Reaction::Waiting);

        // An empty FIRST report is still sessions mode (Some([])).
        let mut core = PetCore::new();
        report(&mut core, 1_000, "agterm", &[]);
        let snapshot = core.snapshot(1_000);
        assert!(snapshot.sessions_mode, "empty set is still sessions mode");
        assert_eq!(snapshot.running_sessions, 0);
        assert_eq!(core.persistent(), Reaction::Idle);
    }

    /// Per-provider replace + isolation + canonical order: a report
    /// replaces exactly its provider's slice; other providers keep their
    /// stored order and values; the store stays sorted by (provider, id).
    #[test]
    fn per_provider_replace_keeps_other_providers() {
        let mut core = PetCore::new();
        report(
            &mut core,
            1_000,
            "agterm",
            &[
                row("agterm", "b", SessionStatus::Running),
                row("agterm", "a", SessionStatus::Idle),
            ],
        );
        report(
            &mut core,
            2_000,
            "manual",
            &[row("manual", "m1", SessionStatus::Running)],
        );
        // Replace agterm's whole set; manual's row survives.
        report(
            &mut core,
            3_000,
            "agterm",
            &[row("agterm", "z", SessionStatus::Blocked)],
        );
        // Stored canonically by (provider, id): agterm/z, manual/m1.
        let tally = core.session_tally().expect("sessions mode");
        assert_eq!(tally.providers, 2);
        assert_eq!(tally.blocked, 1);
        assert_eq!(tally.running, 1);
        assert_eq!(core.snapshot(3_000).running_sessions, 1);

        // Clearing agterm leaves manual running — the mood stays Working.
        report(&mut core, 4_000, "agterm", &[]);
        assert_eq!(core.persistent(), Reaction::Working);
        let tally = core.session_tally().expect("sessions mode");
        assert_eq!(tally.providers, 1);
        assert_eq!(tally.running, 1);
        assert_eq!(core.snapshot(4_000).running_sessions, 1);

        // All blocked → waiting; blocked + completed → waiting; empty →
        // idle. (The caffeinate rule sees running_sessions.)
        report(
            &mut core,
            5_000,
            "manual",
            &[
                row("manual", "m1", SessionStatus::Blocked),
                row("manual", "m2", SessionStatus::Completed),
            ],
        );
        assert_eq!(core.persistent(), Reaction::Waiting);
        assert_eq!(core.snapshot(5_000).running_sessions, 0);
        report(&mut core, 6_000, "manual", &[]);
        assert_eq!(core.persistent(), Reaction::Idle);
        assert_eq!(core.snapshot(6_000).running_sessions, 0);
    }

    /// A repeated, EQUAL report never moves the anchor and never clears
    /// an overlay — periodic resyncs stay free (the no-heartbeat
    /// property, extended to reports).
    #[test]
    fn repeated_equal_report_is_a_no_op_for_persistent_and_overlay() {
        let mut core = PetCore::new();
        report(
            &mut core,
            1_000,
            "agterm",
            &[row("agterm", "s1", SessionStatus::Running)],
        );
        assert_eq!(core.persistent_since_ms(), 1_000);

        // A one-shot flourish on top.
        core.apply(
            2_000,
            PetCommand::React {
                reaction: Reaction::Success,
            },
        );
        assert!(core.overlay.is_some());

        // Same report again: anchor holds, overlay survives.
        let outcome = core.apply(
            3_000,
            PetCommand::SetSessions {
                provider: "agterm".to_owned(),
                sessions: vec![row("agterm", "s1", SessionStatus::Running)],
            },
        );
        assert_eq!(outcome, ApplyOutcome::default());
        assert_eq!(core.persistent_since_ms(), 1_000, "anchor never moved");
        assert!(core.overlay.is_some(), "overlay survives a no-op report");
        assert_eq!(core.snapshot(3_000).reaction, Reaction::Success);
    }

    /// A mood-changing report behaves like a looping react: new
    /// persistent + anchor, stale overlay cleared.
    #[test]
    fn mood_changing_report_clears_the_overlay_and_moves_the_anchor() {
        let mut core = PetCore::new();
        report(
            &mut core,
            1_000,
            "agterm",
            &[row("agterm", "s1", SessionStatus::Running)],
        );
        core.apply(
            2_000,
            PetCommand::React {
                reaction: Reaction::Success,
            },
        );
        assert!(core.overlay.is_some());

        // The runner stops: mood Working → Idle, overlay cleared.
        report(
            &mut core,
            3_000,
            "agterm",
            &[row("agterm", "s1", SessionStatus::Idle)],
        );
        assert!(core.overlay.is_none());
        assert_eq!(core.persistent(), Reaction::Idle);
        assert_eq!(core.persistent_since_ms(), 3_000);
    }

    /// In sessions mode a looping react is ignored for `persistent` and
    /// places the notice bubble (the reaction name in its wire form);
    /// one-shots still play their overlay.
    #[test]
    fn sessions_mode_looping_react_places_the_notice_bubble() {
        let mut core = PetCore::new();
        report(
            &mut core,
            1_000,
            "agterm",
            &[row("agterm", "s1", SessionStatus::Running)],
        );
        let anchor = core.persistent_since_ms();

        let outcome = core.apply(
            2_000,
            PetCommand::React {
                reaction: Reaction::Working,
            },
        );
        assert_eq!(
            outcome,
            ApplyOutcome {
                persistent_changed: false,
                overlay_started: false,
                bubble_shown: true,
            }
        );
        assert_eq!(core.persistent(), Reaction::Working, "mood unchanged");
        assert_eq!(core.persistent_since_ms(), anchor, "anchor unmoved");
        let snapshot = core.snapshot(2_000);
        assert_eq!(
            snapshot.bubble_message.as_deref(),
            Some("pet.react working ignored: sessions mode is active")
        );

        // One-shots still play.
        let outcome = core.apply(
            3_000,
            PetCommand::React {
                reaction: Reaction::Success,
            },
        );
        assert!(outcome.overlay_started);
        assert!(core.overlay.is_some());
        assert_eq!(core.persistent(), Reaction::Working);
    }

    /// The longest reaction name still fits the bubble-length rules.
    #[test]
    fn notice_message_always_fits_say_limits() {
        for reaction in fastpets_pet::ALL_REACTIONS {
            let message = format!("pet.react {reaction} ignored: sessions mode is active");
            assert!(message.chars().count() <= 160, "{message}");
            assert!(
                !message
                    .chars()
                    .any(|c| u32::from(c) < 0x20 || u32::from(c) == 0x7f),
                "{message}"
            );
        }
    }

    /// In sessions mode a say keeps its own message; the looping reaction
    /// part is skipped silently (no notice bubble); a one-shot say
    /// reaction still plays the overlay.
    #[test]
    fn sessions_mode_say_keeps_message_and_skips_looping_reaction() {
        let mut core = PetCore::new();
        report(
            &mut core,
            1_000,
            "agterm",
            &[row("agterm", "s1", SessionStatus::Blocked)],
        );
        assert_eq!(core.persistent(), Reaction::Waiting);
        let anchor = core.persistent_since_ms();

        let outcome = core.apply(
            2_000,
            PetCommand::Say {
                message: "deploy finished!".to_owned(),
                reaction: Some(Reaction::Working),
            },
        );
        assert_eq!(
            outcome,
            ApplyOutcome {
                persistent_changed: false,
                overlay_started: false,
                bubble_shown: true,
            }
        );
        assert_eq!(core.persistent(), Reaction::Waiting, "mood unchanged");
        assert_eq!(core.persistent_since_ms(), anchor);
        let snapshot = core.snapshot(2_000);
        assert_eq!(snapshot.bubble_message.as_deref(), Some("deploy finished!"));

        // A one-shot reaction inside a say still plays.
        let outcome = core.apply(
            3_000,
            PetCommand::Say {
                message: "done".to_owned(),
                reaction: Some(Reaction::Success),
            },
        );
        assert!(outcome.overlay_started);
        assert!(core.overlay.is_some());
    }

    /// Legacy mode is untouched: before any report, reacts and says work
    /// exactly as plan 05 (including the say-with-looping-reaction path).
    #[test]
    fn legacy_mode_reacts_and_says_unchanged() {
        let mut core = PetCore::new();
        let outcome = core.apply(
            1_000,
            PetCommand::Say {
                message: "hi".to_owned(),
                reaction: Some(Reaction::Working),
            },
        );
        assert!(outcome.persistent_changed && outcome.bubble_shown);
        assert_eq!(core.persistent(), Reaction::Working);
        assert!(!core.snapshot(1_000).sessions_mode);

        // A looping react while an overlay shows still supersedes it.
        core.apply(
            2_000,
            PetCommand::React {
                reaction: Reaction::Success,
            },
        );
        core.apply(
            3_000,
            PetCommand::React {
                reaction: Reaction::Working,
            },
        );
        assert!(core.overlay.is_none());
        assert_eq!(core.persistent_since_ms(), 3_000);
    }

    /// `advance` still never touches `persistent`, sessions or not.
    #[test]
    fn advance_never_touches_persistent_in_sessions_mode() {
        let mut core = PetCore::new();
        report(
            &mut core,
            1_000,
            "agterm",
            &[row("agterm", "s1", SessionStatus::Running)],
        );
        core.apply(
            2_000,
            PetCommand::Say {
                message: "everything at once".to_owned(),
                reaction: Some(Reaction::Success),
            },
        );
        let before = (core.persistent(), core.persistent_since_ms());
        let transitions = core.advance(1_000_000);
        assert_eq!(
            transitions,
            vec![
                Transition::OverlayExpired {
                    reaction: Reaction::Success
                },
                Transition::BubbleExpired,
            ]
        );
        assert_eq!((core.persistent(), core.persistent_since_ms()), before);
    }

    /// The `session_mood` aggregation table over mixed providers.
    #[test]
    fn session_mood_table() {
        let cases: [&[SessionStatus]; 6] = [
            &[],
            &[SessionStatus::Idle],
            &[SessionStatus::Completed, SessionStatus::Idle],
            &[SessionStatus::Running],
            &[SessionStatus::Idle, SessionStatus::Running],
            &[SessionStatus::Blocked],
        ];
        let moods = [
            Reaction::Idle,
            Reaction::Idle,
            Reaction::Idle,
            Reaction::Working,
            Reaction::Working,
            Reaction::Waiting,
        ];
        for (statuses, mood) in cases.iter().zip(moods) {
            let reports: Vec<SessionReport> = statuses
                .iter()
                .enumerate()
                .map(|(i, status)| row("p", &format!("s{i}"), *status))
                .collect();
            assert_eq!(session_mood(&reports), mood, "statuses: {statuses:?}");
        }
        // Blocked outranks running, across providers.
        let mixed = vec![
            row("a", "1", SessionStatus::Running),
            row("b", "2", SessionStatus::Blocked),
        ];
        assert_eq!(session_mood(&mixed), Reaction::Waiting);
    }

    /// The snapshot projection carries the sessions fields: a
    /// running-count change with an UNCHANGED mood still publishes a
    /// fresh snapshot (`status` sees the new counts).
    #[test]
    fn snapshot_carries_sessions_mode_and_running_count() {
        use crate::PetHandle;

        let handle = PetHandle::new();
        assert!(!handle.load_snapshot().sessions_mode);

        handle.apply(
            1_000,
            PetCommand::SetSessions {
                provider: "agterm".to_owned(),
                sessions: vec![
                    row("agterm", "s1", SessionStatus::Running),
                    row("agterm", "s2", SessionStatus::Running),
                ],
            },
        );
        assert_eq!(handle.load_snapshot().running_sessions, 2);

        // Same mood (working), fewer runners — the published snapshot
        // still carries the new count.
        handle.apply(
            2_000,
            PetCommand::SetSessions {
                provider: "agterm".to_owned(),
                sessions: vec![row("agterm", "s1", SessionStatus::Running)],
            },
        );
        assert_eq!(handle.load_snapshot().running_sessions, 1);
        assert_eq!(handle.load_snapshot().reaction, Reaction::Working);
        assert_eq!(
            handle.persistent_reaction(),
            Reaction::Working,
            "the caffeinate legacy path reads the persistent reaction"
        );
        assert_eq!(
            handle.session_tally(),
            Some(SessionTally {
                providers: 1,
                running: 1,
                ..SessionTally::default()
            })
        );
    }

    /// The session tally counts over ALL providers.
    #[test]
    fn session_tally_spans_all_providers() {
        let mut core = PetCore::new();
        assert_eq!(core.session_tally(), None, "legacy mode has no tally");
        report(
            &mut core,
            1_000,
            "agterm",
            &[
                row("agterm", "s1", SessionStatus::Running),
                row("agterm", "s2", SessionStatus::Blocked),
                row("agterm", "s3", SessionStatus::Completed),
                row("agterm", "s4", SessionStatus::Idle),
            ],
        );
        report(
            &mut core,
            2_000,
            "manual",
            &[row("manual", "m1", SessionStatus::Running)],
        );
        assert_eq!(
            core.session_tally(),
            Some(SessionTally {
                providers: 2,
                running: 2,
                blocked: 1,
                completed: 1,
                idle: 1,
            })
        );
        // An empty store (all providers cleared) is still sessions mode.
        report(&mut core, 3_000, "agterm", &[]);
        report(&mut core, 4_000, "manual", &[]);
        assert_eq!(
            core.session_tally(),
            Some(SessionTally {
                providers: 0,
                running: 0,
                blocked: 0,
                completed: 0,
                idle: 0,
            })
        );
        assert!(core.snapshot(4_000).sessions_mode);
    }
}
