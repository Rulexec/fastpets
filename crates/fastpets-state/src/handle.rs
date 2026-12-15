//! [`PetHandle`]: the shared, thread-safe wrapper around
//! [`PetCore`](crate::PetCore) — a mutex for writers (server handler
//! threads, ticker), an [`ArcSwap`] for cheap lock-free snapshot reads
//! (`status`), and an injected wake callback the renderer installs to
//! request a repaint after a state change.

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::MutexGuard;

use arc_swap::ArcSwap;

use crate::Reaction;
use crate::model::{ApplyOutcome, PetCommand, PetCore, PetSnapshot, SessionTally, Transition};

/// The shared pet state machine.
///
/// - [`PetHandle::apply`] (server threads): lock, apply, fold immediate
///   expiries, publish the snapshot, then call `wake` exactly once —
///   outside the lock.
/// - [`PetHandle::advance_and_snapshot`] (renderer repaint / headless
///   ticker): lock, advance, publish if the snapshot changed, return it.
/// - [`PetHandle::load_snapshot`] (status): a lock-free read of the last
///   published snapshot.
pub struct PetHandle {
    core: Mutex<PetCore>,
    snapshot: ArcSwap<PetSnapshot>,
    /// Renderer wake-up (eframe `request_repaint` / winit proxy event);
    /// a no-op in headless.
    wake: Box<dyn Fn() + Send + Sync>,
}

impl PetHandle {
    /// A handle with a no-op wake (headless, tests).
    pub fn new() -> Self {
        Self::with_wake(Box::new(|| {}))
    }

    /// A handle whose `wake` callback fires after every successful
    /// [`PetHandle::apply`]. Anchored at t=0 (tests, back-compat); the
    /// bin uses [`PetHandle::with_wake_at`] with a real clock reading.
    pub fn with_wake(wake: Box<dyn Fn() + Send + Sync>) -> Self {
        Self::with_wake_at(0, wake)
    }

    /// [`PetHandle::with_wake`], with the idle phase anchored at
    /// `now_ms` (see [`PetCore::new_at`]) — the bin passes a real clock
    /// reading so a never-re-anchored looping state starts its phase
    /// near zero instead of near the Unix epoch.
    pub fn with_wake_at(now_ms: u64, wake: Box<dyn Fn() + Send + Sync>) -> Self {
        let core = PetCore::new_at(now_ms);
        let snapshot = ArcSwap::from_pointee(core.snapshot(now_ms));
        Self {
            core: Mutex::new(core),
            snapshot,
            wake,
        }
    }

    fn lock_core(&self) -> MutexGuard<'_, PetCore> {
        self.core
            .lock()
            .expect("fastpets-state: pet core mutex poisoned")
    }

    /// Apply a command at `now_ms`, fold in any expiries that are already
    /// due, publish the fresh snapshot, and wake the renderer exactly
    /// once (outside the lock).
    pub fn apply(&self, now_ms: u64, cmd: PetCommand) -> ApplyOutcome {
        let outcome = {
            let mut core = self.lock_core();
            let outcome = core.apply(now_ms, cmd);
            core.advance(now_ms);
            self.snapshot.store(Arc::new(core.snapshot(now_ms)));
            outcome
        };
        (self.wake)();
        outcome
    }

    /// Advance to `now_ms` (dropping expired overlays/bubbles), publish
    /// the snapshot when it changed, and return it together with the
    /// state-change events [`PetCore::advance`] produced (the bin logs
    /// them: overlay/bubble expiry). The renderer/headless ticker calls
    /// this on every repaint/tick.
    pub fn advance_and_snapshot(&self, now_ms: u64) -> (Arc<PetSnapshot>, Vec<Transition>) {
        let mut core = self.lock_core();
        let transitions = core.advance(now_ms);
        let fresh = Arc::new(core.snapshot(now_ms));
        let changed = {
            let current = self.snapshot.load();
            // `load()` guards the stored Arc, so deref twice to compare
            // the snapshots themselves.
            **current != *fresh
        };
        if changed {
            self.snapshot.store(fresh.clone());
        }
        (fresh, transitions)
    }

    /// Lock-free read of the last published snapshot (for `status`).
    pub fn load_snapshot(&self) -> Arc<PetSnapshot> {
        self.snapshot.load_full()
    }

    /// The persistent (looping) reaction, under the lock — the caffeinate
    /// condition's legacy-mode input (plan 10). In sessions mode this is
    /// the session-derived mood by construction.
    pub fn persistent_reaction(&self) -> Reaction {
        self.lock_core().persistent()
    }

    /// Counts over ALL providers' stored sessions; `None` in legacy mode
    /// (for the `status` wire extension, plan 10).
    pub fn session_tally(&self) -> Option<SessionTally> {
        self.lock_core().session_tally()
    }

    /// Set renderer presence (headless → false, windowed → true while the
    /// window exists) and publish the updated snapshot.
    pub fn set_visible(&self, now_ms: u64, visible: bool) {
        let mut core = self.lock_core();
        core.set_visible(visible);
        self.snapshot.store(Arc::new(core.snapshot(now_ms)));
    }

    /// The earliest pending state-change deadline after `now_ms`, for
    /// repaint scheduling (`None` when steady). See
    /// [`PetCore::next_deadline_ms`](crate::PetCore::next_deadline_ms).
    pub fn next_deadline_ms(&self, now_ms: u64) -> Option<u64> {
        self.lock_core().next_deadline_ms(now_ms)
    }
}

impl Default for PetHandle {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use fastpets_pet::Reaction;
    use fastpets_pet::SpriteState;

    use super::*;
    use crate::status_label;

    /// Plan test 10 — apply wakes exactly once per call (a no-op react
    /// still counts as a call) and publishes a fresh snapshot, readable
    /// lock-free via `load_snapshot`.
    #[test]
    fn apply_wakes_once_and_publishes_snapshot() {
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        let handle = PetHandle::with_wake(Box::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }));

        // The constructor publishes an initial (idle) snapshot.
        let initial = handle.load_snapshot();
        assert_eq!(initial.reaction, Reaction::Idle);
        assert_eq!(initial.pill_label, None);

        let outcome = handle.apply(
            7_000,
            PetCommand::React {
                reaction: Reaction::Waiting,
            },
        );
        assert!(outcome.persistent_changed);
        assert_eq!(wakes.load(Ordering::SeqCst), 1, "one wake per apply");

        let snapshot = handle.load_snapshot();
        assert_eq!(snapshot.reaction, Reaction::Waiting);
        assert_eq!(snapshot.pill_label, Some("Waiting"));
        assert_eq!(snapshot.sprite_state, SpriteState::Waiting);
        assert_eq!(snapshot.sprite_started_at_ms, 7_000);

        // A no-op react still applies (and wakes) exactly once; a say too.
        handle.apply(
            7_100,
            PetCommand::React {
                reaction: Reaction::Waiting,
            },
        );
        handle.apply(
            7_200,
            PetCommand::Say {
                message: "hi".to_owned(),
                reaction: None,
            },
        );
        assert_eq!(wakes.load(Ordering::SeqCst), 3);
        assert_eq!(
            handle.load_snapshot().bubble_message.as_deref(),
            Some("hi"),
            "snapshot is fresh after apply"
        );
    }

    /// advance_and_snapshot publishes expiries AND returns the transition
    /// events: the overlay drops at its pill boundary; a persistent
    /// reaction set by say survives the bubble's death (the ticker path).
    #[test]
    fn advance_and_snapshot_publishes_expiry() {
        let handle = PetHandle::new();
        handle.apply(
            1_000,
            PetCommand::React {
                reaction: Reaction::Success,
            },
        );
        assert_eq!(handle.load_snapshot().reaction, Reaction::Success);

        // Before the boundary: no transitions yet.
        let (snapshot, transitions) = handle.advance_and_snapshot(1_000 + 4_000 - 1);
        assert!(transitions.is_empty(), "not yet expired");
        assert_eq!(snapshot.reaction, Reaction::Success);

        let (snapshot, transitions) = handle.advance_and_snapshot(1_000 + 4_000);
        assert_eq!(
            transitions,
            vec![Transition::OverlayExpired {
                reaction: Reaction::Success
            }],
            "expiry event surfaced for logging"
        );
        assert_eq!(snapshot.reaction, Reaction::Idle, "pill boundary passed");
        assert_eq!(snapshot.pill_label, None);
        assert_eq!(handle.load_snapshot().reaction, Reaction::Idle, "published");

        // Transitions are one-shot: the next advance reports nothing new.
        let (_, transitions) = handle.advance_and_snapshot(1_000 + 5_000);
        assert!(transitions.is_empty(), "transitions must not repeat");
    }

    #[test]
    fn ticker_path_expires_bubble_but_not_persistent() {
        let handle = PetHandle::new();
        handle.apply(
            1_000,
            PetCommand::Say {
                message: "done!".to_owned(),
                reaction: Some(Reaction::Working),
            },
        );
        let (snapshot, transitions) = handle.advance_and_snapshot(1_000 + 4_000);
        assert_eq!(transitions, vec![Transition::BubbleExpired]);
        assert_eq!(snapshot.bubble_message, None);
        assert_eq!(snapshot.reaction, Reaction::Working);
        assert_eq!(snapshot.pill_label, Some("Working"));
        assert_eq!(snapshot.sprite_started_at_ms, 1_000);
    }

    /// `with_wake_at` anchors the initial snapshot at the given time and
    /// publishes it; `with_wake`/`new` keep the t=0 back-compat anchor.
    #[test]
    fn with_wake_at_anchors_the_initial_snapshot() {
        let handle = PetHandle::with_wake_at(1_700_000_000_000, Box::new(|| {}));
        let initial = handle.load_snapshot();
        assert_eq!(initial.reaction, Reaction::Idle);
        assert_eq!(initial.sprite_started_at_ms, 1_700_000_000_000);
        let (snapshot, transitions) = handle.advance_and_snapshot(1_700_000_000_250);
        assert!(transitions.is_empty());
        assert_eq!(snapshot.sprite_started_at_ms, 1_700_000_000_000);
        assert_eq!(
            PetHandle::new().load_snapshot().sprite_started_at_ms,
            0,
            "back-compat anchor stays t=0"
        );
    }

    #[test]
    fn set_visible_publishes() {
        let handle = PetHandle::new();
        assert!(!handle.load_snapshot().visible);
        handle.set_visible(100, true);
        assert!(handle.load_snapshot().visible);
        handle.set_visible(200, false);
        assert!(!handle.load_snapshot().visible);
    }

    #[test]
    fn next_deadline_delegates_to_core() {
        let handle = PetHandle::new();
        assert_eq!(handle.next_deadline_ms(0), None);
        handle.apply(
            1_000,
            PetCommand::React {
                reaction: Reaction::Success,
            },
        );
        assert_eq!(handle.next_deadline_ms(1_000), Some(1_000 + 1_680));
    }

    /// Plan test 11 — 8 threads hammering apply/advance concurrently:
    /// after quiescing, the snapshot is consistent (reaction within the
    /// applied set, pill matching the reaction), with no deadlock and no
    /// panic.
    #[test]
    fn eight_thread_hammer_stays_consistent() {
        const THREADS: u64 = 8;
        const ITERATIONS: u64 = 500;
        // Each thread gets its own time range; ranges interleave across
        // threads, so `now` moves non-monotonically under contention —
        // the invariants must hold anyway.
        const SPAN_MS: u64 = 1_000_000;
        const MAX_NOW: u64 = 1_000 + THREADS * SPAN_MS;

        let handle = Arc::new(PetHandle::new());
        let mut threads = Vec::new();
        for thread_id in 0..THREADS {
            let handle = Arc::clone(&handle);
            threads.push(std::thread::spawn(move || {
                // Looping: Working/Waiting/Thinking; one-shot: Success.
                let reactions = [
                    Reaction::Working,
                    Reaction::Waiting,
                    Reaction::Thinking,
                    Reaction::Success,
                ];
                for i in 0..ITERATIONS {
                    let now = 1_000 + thread_id * SPAN_MS + i;
                    match i % 4 {
                        0 | 1 => {
                            let reaction = reactions[((thread_id + i) as usize) % reactions.len()];
                            handle.apply(now, PetCommand::React { reaction });
                        }
                        2 => {
                            let with_reaction = i % 8 == 2;
                            handle.apply(
                                now,
                                PetCommand::Say {
                                    message: format!("msg-{thread_id}-{i}"),
                                    reaction: with_reaction.then_some(Reaction::Thinking),
                                },
                            );
                        }
                        _ => {
                            let (snapshot, _) = handle.advance_and_snapshot(now);
                            // Mid-flight: the effective reaction is one of
                            // the applied set (Idle + the four above), and
                            // the pill always matches the reaction.
                            assert!(
                                matches!(
                                    snapshot.reaction,
                                    Reaction::Idle
                                        | Reaction::Working
                                        | Reaction::Waiting
                                        | Reaction::Thinking
                                        | Reaction::Success
                                ),
                                "unexpected reaction {:?}",
                                snapshot.reaction
                            );
                            assert_eq!(snapshot.pill_label, status_label(snapshot.reaction));
                            assert!(snapshot.sprite_started_at_ms <= MAX_NOW);
                        }
                    }
                }
            }));
        }
        for thread in threads {
            thread.join().expect("hammer threads must not panic");
        }

        // Quiesce: one advance far past everything drops overlays and
        // bubbles; the persistent reaction must be one of the loopings.
        let (snapshot, _) = handle.advance_and_snapshot(MAX_NOW + 100_000);
        assert!(matches!(
            snapshot.reaction,
            Reaction::Idle | Reaction::Working | Reaction::Waiting | Reaction::Thinking
        ));
        assert!(snapshot.bubble_message.is_none());
        assert_eq!(snapshot.pill_label, status_label(snapshot.reaction));
        assert!(snapshot.sprite_started_at_ms <= MAX_NOW);
    }
}
