//! The caffeinate supervisor (plan 10): ONE `caffeinate -ids` child
//! process while work is in progress, so the Mac does not sleep.
//!
//! Split into a pure decision core — [`work_like`], [`condition`],
//! [`decide`] (the plan's transition table, unit-tested standalone) — and
//! the [`Caffeinate`] supervisor that owns the process handle, the grace
//! deadline, and the last-known condition. The supervisor NEVER paints and
//! never adds a wake source: it only reads events that already exist (the
//! `Wake`/`Stats` ticks) and spawns/kills a child.
//!
//! Rules (plan 10, decisions 3 + 6):
//!
//! - Sessions mode: caffeinate runs while at least one session has status
//!   `running` (a blocked session does not stop it when another session
//!   still runs). Legacy mode (no report ever arrived): the persistent
//!   reaction drives it — work-like reactions are `working`, `running`,
//!   `editing`, `testing`, `thinking`.
//! - One process maximum, owned by this struct (it holds the only
//!   `Child` handle). Not one process per session.
//! - 60 s grace ([`GRACE_MS`]) between the end of the condition and the
//!   stop, so a short pause between two tasks does not restart the
//!   process. The stop lands in `(60, 61] s` — the 1 Hz `Stats` tick
//!   checks the deadline.
//! - The toggle turned off stops the process immediately (and at quit).
//!   Turned on again, the process starts at once when the condition
//!   holds.
//! - A spawn failure logs one warning and retries only on the next rising
//!   edge (or re-enable), so a missing binary cannot spam the log.
//! - Orphan hardening: the child runs as `caffeinate -ids -w <fastpets
//!   pid>` (user decision 2026-11-20), so caffeinate exits BY ITSELF as
//!   soon as fastpets is gone — covering every exit path, including the
//!   signal-triggered `process::exit(0)` that bypasses [`Caffeinate::
//!   shutdown`], a SIGKILL, and a crash. The clean paths (toggle off,
//!   quit) still stop it promptly via kill + reap instead of waiting
//!   for caffeinate's pid poll (~1 s) to notice.

use std::process::Child;
use std::process::Command;
use std::time::Instant;

use fastpets_state::Reaction;

/// The grace period between the condition ending and the process stop.
pub(crate) const GRACE_MS: u64 = 60_000;

/// Whether a reaction counts as work in legacy mode (plan 10 decision 3):
/// `working`, `running`, `editing`, `testing`, `thinking`.
pub(crate) fn work_like(reaction: Reaction) -> bool {
    matches!(
        reaction,
        Reaction::Working
            | Reaction::Running
            | Reaction::Editing
            | Reaction::Testing
            | Reaction::Thinking
    )
}

/// The caffeinate condition: exact in sessions mode (at least one
/// running session), reaction-based in legacy mode (a work-like
/// persistent reaction).
pub(crate) fn condition(sessions_mode: bool, running: u32, persistent: Reaction) -> bool {
    if sessions_mode {
        running > 0
    } else {
        work_like(persistent)
    }
}

/// One supervisor transition, from the plan's decision table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Decision {
    /// Nothing to do.
    None,
    /// Spawn the child; clear any armed grace.
    Start,
    /// Kill + reap the child now; clear any armed grace.
    StopNow,
    /// Arm the grace deadline at `now + GRACE_MS` (only when none is
    /// armed — the table's "wait" row keeps the original deadline).
    ArmGrace,
    /// Clear the armed grace (the condition returned in time).
    CancelGrace,
}

/// The transition table (plan 10 §4). Pure: every input combination maps
/// to exactly one decision, and applying a decision makes re-evaluating
/// the same state a `None` — except `Start` after a failed spawn, which
/// the supervisor gates on the condition's next rising edge.
pub(crate) fn decide(
    enabled: bool,
    condition: bool,
    child_alive: bool,
    grace_armed: bool,
) -> Decision {
    if !enabled {
        return if child_alive {
            Decision::StopNow
        } else {
            Decision::None
        };
    }
    match (condition, child_alive, grace_armed) {
        // Condition holds, nothing running: start (and clear grace).
        (true, false, _) => Decision::Start,
        // Condition holds again while the grace was running out.
        (true, true, true) => Decision::CancelGrace,
        (true, true, false) => Decision::None,
        // Condition ended while the child runs: arm the grace once, then
        // wait out the deadline.
        (false, true, false) => Decision::ArmGrace,
        (false, true, true) => Decision::None,
        (false, false, _) => Decision::None,
    }
}

/// Why the child stopped (log discipline).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopReason {
    GraceElapsed,
    ToggleOff,
    Quit,
}

impl StopReason {
    fn as_str(self) -> &'static str {
        match self {
            StopReason::GraceElapsed => "grace elapsed",
            StopReason::ToggleOff => "toggle off",
            StopReason::Quit => "quit",
        }
    }
}

/// The supervisor: owns the toggle state, the one child handle, the grace
/// deadline, and the last-known condition (starts `false`, so a launch
/// into a true condition is a rising edge).
pub(crate) struct Caffeinate {
    enabled: bool,
    child: Option<Child>,
    grace_deadline: Option<Instant>,
    last_condition: bool,
    /// A spawn attempt failed; suppress retries until the condition's
    /// next rising edge (or a re-enable), so a missing binary cannot
    /// spam the log once per tick.
    spawn_failed: bool,
    /// The child command. `caffeinate -ids -w <pid>` in production (the
    /// `-w` makes caffeinate exit on its own once fastpets is gone —
    /// orphan hardening); `/bin/sleep` in the lifecycle tests (the
    /// plan's test recipe — sleep would not parse `-w`, and the tests
    /// stop the child explicitly anyway).
    program: &'static str,
    args: Vec<String>,
    /// Test-only spawn counter (asserts the retry-on-next-edge rule).
    #[cfg(test)]
    spawn_attempts: usize,
}

impl Caffeinate {
    /// The production supervisor: `caffeinate -ids -w <our pid>` — the
    /// assertions plus the self-exit watch on fastpets's pid, so no
    /// caffeinate survives fastpets on ANY exit path (see the module
    /// docs).
    pub(crate) fn new(enabled: bool) -> Self {
        Self::with_args(
            enabled,
            "caffeinate",
            vec![
                "-ids".to_owned(),
                "-w".to_owned(),
                std::process::id().to_string(),
            ],
        )
    }

    /// The supervisor with an explicit child program and arguments
    /// (lifecycle tests use `/bin/sleep` as the child, per the plan).
    #[cfg_attr(not(test), allow(unused))]
    pub(crate) fn with_program(
        enabled: bool,
        program: &'static str,
        args: &'static [&'static str],
    ) -> Self {
        Self::with_args(
            enabled,
            program,
            args.iter().map(|arg| (*arg).to_owned()).collect(),
        )
    }

    fn with_args(enabled: bool, program: &'static str, args: Vec<String>) -> Self {
        Self {
            enabled,
            child: None,
            grace_deadline: None,
            last_condition: false,
            spawn_failed: false,
            program,
            args,
            #[cfg(test)]
            spawn_attempts: 0,
        }
    }

    /// The menu toggle handler. Off → `StopNow`. On → evaluate at once
    /// with the last known condition.
    pub(crate) fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
        if on {
            // A re-enable is a fresh chance for a previously failed
            // spawn ("turned on again, the process starts at once when
            // the condition holds").
            self.spawn_failed = false;
        }
        self.evaluate();
    }

    /// Feed a condition change. Rising edges (and only they) re-arm
    /// spawn retries; the decision itself is idempotent, so a stable
    /// condition evaluates to `None`.
    pub(crate) fn on_condition(&mut self, cond: bool) {
        if cond && !self.last_condition {
            self.spawn_failed = false;
        }
        self.last_condition = cond;
        self.evaluate();
    }

    /// The 1 Hz stats tick: reap a child that died on its own (logging a
    /// warning — the next evaluation restarts it when the condition
    /// holds), then check the grace deadline (stop the child when the
    /// grace passed and the condition is still false), then re-evaluate
    /// (the respawn path for a reaped child).
    pub(crate) fn on_tick(&mut self) {
        if let Some(mut child) = self.child.take() {
            match child.try_wait() {
                // Died on its own: the slot stays clear; the warning is
                // the only signal (caffeinate holds no state worth more).
                Ok(Some(_)) => {
                    tracing::warn!(
                        pid = child.id(),
                        "caffeinate process died on its own; it will restart when the condition holds"
                    );
                }
                other => {
                    if let Err(err) = other {
                        tracing::warn!(error = %err, "caffeinate try_wait failed");
                    }
                    self.child = Some(child);
                }
            }
        }
        if let Some(deadline) = self.grace_deadline
            && Instant::now() >= deadline
        {
            self.grace_deadline = None;
            if !self.last_condition {
                self.stop_child(StopReason::GraceElapsed);
            }
        }
        self.evaluate();
    }

    /// Stop and reap; called once after the event loop exits — one code
    /// path covers menu quit and window close.
    pub(crate) fn shutdown(&mut self) {
        self.grace_deadline = None;
        self.stop_child(StopReason::Quit);
    }

    /// Apply [`decide`] to the current state.
    fn evaluate(&mut self) {
        let decision = decide(
            self.enabled,
            self.last_condition,
            self.child.is_some(),
            self.grace_deadline.is_some(),
        );
        match decision {
            Decision::None => {}
            Decision::Start => {
                self.grace_deadline = None;
                if !self.spawn_failed {
                    self.spawn();
                }
            }
            Decision::StopNow => {
                self.grace_deadline = None;
                self.stop_child(StopReason::ToggleOff);
            }
            Decision::ArmGrace => {
                self.grace_deadline =
                    Some(Instant::now() + std::time::Duration::from_millis(GRACE_MS));
                tracing::info!(grace_ms = GRACE_MS, "caffeinate grace armed");
            }
            Decision::CancelGrace => {
                if self.grace_deadline.take().is_some() {
                    tracing::debug!("caffeinate grace canceled");
                }
            }
        }
    }

    /// Spawn the child. A failure logs ONE warning and suppresses
    /// retries until the next rising edge / re-enable.
    fn spawn(&mut self) {
        #[cfg(test)]
        {
            self.spawn_attempts += 1;
        }
        match Command::new(self.program).args(&self.args).spawn() {
            Ok(child) => {
                tracing::info!(
                    pid = child.id(),
                    program = self.program,
                    "caffeinate process started"
                );
                self.child = Some(child);
            }
            Err(err) => {
                tracing::warn!(error = %err, program = self.program, "cannot spawn caffeinate process");
                self.spawn_failed = true;
            }
        }
    }

    /// Kill (SIGKILL — caffeinate holds no state) + wait, so no zombie
    /// remains. Exactly one child can exist: the struct holds the only
    /// handle.
    fn stop_child(&mut self, reason: StopReason) {
        if let Some(mut child) = self.child.take() {
            let pid = child.id();
            if let Err(err) = child.kill() {
                // The child may already be dead (raced a self-exit);
                // wait() below still reaps it.
                tracing::debug!(pid, error = %err, "caffeinate kill failed (already dead?)");
            }
            match child.wait() {
                Ok(_) => {
                    tracing::info!(pid, reason = reason.as_str(), "caffeinate process stopped")
                }
                Err(err) => tracing::warn!(pid, error = %err, "caffeinate reap failed"),
            }
        }
    }

    /// The live child's pid (log/tests).
    #[cfg_attr(not(test), allow(unused))]
    pub(crate) fn child_pid(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    /// The configured child command line (tests pin the `-w` hardening).
    #[cfg(test)]
    fn child_args(&self) -> &[String] {
        &self.args
    }

    /// The configured child program (tests).
    #[cfg(test)]
    fn program_for_test(&self) -> &'static str {
        self.program
    }

    /// Test hook: whether the grace deadline is armed.
    #[cfg(test)]
    fn grace_armed(&self) -> bool {
        self.grace_deadline.is_some()
    }

    /// Test hook: backdate the grace deadline so the next `on_tick`
    /// sees it as passed.
    #[cfg(test)]
    fn expire_grace(&mut self) {
        self.grace_deadline = Some(Instant::now() - std::time::Duration::from_millis(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The production command line carries the orphan hardening:
    /// `caffeinate -ids -w <our pid>` — caffeinate exits by itself once
    /// fastpets is gone, on any exit path.
    #[test]
    fn production_child_watches_our_pid() {
        let c = Caffeinate::new(true);
        assert_eq!(c.program_for_test(), "caffeinate");
        assert_eq!(
            c.child_args(),
            &[
                "-ids".to_owned(),
                "-w".to_owned(),
                std::process::id().to_string()
            ],
            "the -w self-exit watch must be part of the production args"
        );
    }

    /// The work-like table (plan 10 decision 3).
    #[test]
    fn work_like_table() {
        for reaction in fastpets_pet::ALL_REACTIONS {
            let want = matches!(
                reaction,
                Reaction::Working
                    | Reaction::Running
                    | Reaction::Editing
                    | Reaction::Testing
                    | Reaction::Thinking
            );
            assert_eq!(work_like(reaction), want, "work_like({reaction})");
        }
    }

    /// The condition: exact in sessions mode, reaction-based in legacy.
    #[test]
    fn condition_modes() {
        // Sessions mode: only the running count matters.
        assert!(condition(true, 1, Reaction::Idle));
        assert!(condition(true, 3, Reaction::Idle));
        assert!(!condition(true, 0, Reaction::Working));
        assert!(!condition(true, 0, Reaction::Waiting));
        // Legacy mode: the persistent reaction decides.
        assert!(condition(false, 0, Reaction::Working));
        assert!(condition(false, 0, Reaction::Thinking));
        assert!(!condition(false, 0, Reaction::Idle));
        assert!(!condition(false, 0, Reaction::Waiting));
        assert!(
            !condition(false, 7, Reaction::Idle),
            "legacy ignores sessions"
        );
    }

    /// The full decision table, row by row.
    #[test]
    fn decide_table() {
        use Decision::*;
        // enabled=false: stop when a child lives, else nothing.
        for cond in [true, false] {
            for armed in [true, false] {
                assert_eq!(decide(false, cond, true, armed), StopNow);
                assert_eq!(decide(false, cond, false, armed), None);
            }
        }
        // enabled=true, condition=true.
        for armed in [true, false] {
            assert_eq!(decide(true, true, false, armed), Start, "no child → Start");
        }
        assert_eq!(decide(true, true, true, true), CancelGrace);
        assert_eq!(decide(true, true, true, false), None);
        // enabled=true, condition=false.
        assert_eq!(decide(true, false, true, false), ArmGrace);
        assert_eq!(decide(true, false, true, true), None, "wait out the grace");
        for armed in [true, false] {
            assert_eq!(decide(true, false, false, armed), None);
        }
    }

    /// Decisions are idempotent: applying one and re-evaluating yields
    /// `Decision::None` (the supervisor may evaluate every tick).
    #[test]
    fn decide_is_idempotent_under_reapplication() {
        // Start applied → child alive → steady rows.
        assert_eq!(decide(true, true, true, false), Decision::None);
        // ArmGrace applied → armed → wait.
        assert_eq!(decide(true, false, true, true), Decision::None);
        // CancelGrace applied → disarmed → steady.
        assert_eq!(decide(true, true, true, false), Decision::None);
        // StopNow applied → no child → nothing.
        assert_eq!(decide(true, false, false, false), Decision::None);
    }

    /// The lifecycle with `/bin/sleep` as the child (the plan's recipe):
    /// rising edge starts, stable does not re-spawn, falling arms the
    /// grace, a re-rise cancels it, the elapsed grace stops, and the
    /// expired-deadline-under-a-returned-condition does not.
    #[test]
    fn lifecycle_with_sleep_child() {
        let mut c = Caffeinate::with_program(true, "/bin/sleep", &["30"]);

        // Disabled supervisor never starts.
        let mut off = Caffeinate::with_program(false, "/bin/sleep", &["30"]);
        off.on_condition(true);
        assert_eq!(off.child_pid(), None);

        c.on_condition(true); // rising → Start
        let pid = c.child_pid().expect("child started");
        c.on_condition(true); // stable → None (same child)
        assert_eq!(c.child_pid(), Some(pid));

        c.on_condition(false); // falling → ArmGrace
        assert!(c.grace_armed());
        c.on_condition(true); // rising again → CancelGrace
        assert!(!c.grace_armed());
        assert_eq!(c.child_pid(), Some(pid), "grace cancel keeps the child");

        // The elapsed grace under a FALSE condition stops the child.
        c.on_condition(false); // arm again
        c.expire_grace();
        c.on_tick();
        assert_eq!(c.child_pid(), None, "grace elapsed → stopped + reaped");

        c.on_tick(); // no child, condition false → nothing
        assert_eq!(c.child_pid(), None);

        c.shutdown(); // idempotent no-op without a child
        assert_eq!(c.child_pid(), None);
    }

    /// The toggle: off stops at once; on restarts immediately when the
    /// condition holds (no edge needed).
    #[test]
    fn toggle_stops_and_restarts_at_once() {
        let mut c = Caffeinate::with_program(true, "/bin/sleep", &["30"]);
        c.on_condition(true);
        assert!(c.child_pid().is_some());

        c.set_enabled(false); // StopNow, grace cleared
        assert_eq!(c.child_pid(), None);
        assert!(!c.grace_armed());

        // Still disabled: condition changes do nothing.
        c.on_condition(false);
        c.on_condition(true);
        assert_eq!(c.child_pid(), None);

        // Re-enabled with the last known condition true: start at once.
        c.set_enabled(true);
        let pid = c.child_pid().expect("re-enabled → restarted");
        c.shutdown(); // quit stops + reaps
        assert_eq!(c.child_pid(), None);
        assert_ne!(Some(pid), c.child_pid());
    }

    /// A child that died on its own is reaped and restarted on the next
    /// tick while the condition holds (a short-lived `sleep`).
    #[test]
    fn dead_child_is_reaped_and_restarted() {
        let mut c = Caffeinate::with_program(true, "/bin/sleep", &["0.05"]);
        c.on_condition(true);
        let first = c.child_pid().expect("child started");
        // Give the child time to exit on its own.
        std::thread::sleep(std::time::Duration::from_millis(300));
        // The slot still holds the (exited) child until a tick reaps it.
        c.on_tick();
        let second = c.child_pid().expect("restarted after reaping");
        assert_ne!(first, second, "the dead child was replaced");
        c.shutdown();
    }

    /// A spawn failure retries only on the next rising edge (or
    /// re-enable) — never once per tick.
    #[test]
    fn spawn_failure_retries_only_on_the_next_edge() {
        let mut c = Caffeinate::with_program(true, "/nonexistent/caffeinate-xyz", &[]);
        c.on_condition(true); // rising → Start attempt #1
        assert_eq!(c.spawn_attempts, 1);
        assert_eq!(c.child_pid(), None);

        c.on_tick(); // suppressed
        c.on_tick();
        assert_eq!(c.spawn_attempts, 1, "no retry per tick");

        c.on_condition(false); // falling: nothing to do
        c.on_condition(true); // rising → retry (#2)
        assert_eq!(c.spawn_attempts, 2);

        c.set_enabled(false); // …and a re-enable also retries
        c.set_enabled(true);
        assert_eq!(c.spawn_attempts, 3);
    }
}
