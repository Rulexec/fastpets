//! The pet event log and its readers (plan 11): a bounded ring of the
//! newest [`EVENT_LOG_CAP`] events plus per-subscription readers that
//! park on a condition variable until events are due.
//!
//! std-threads only, the [`crate::semaphore`] pattern: one mutex + one
//! condvar. The push side locks, mutates, notifies — microseconds; with
//! no reader the notify is a no-op, so the idle cost is zero. A parked
//! reader thread holds one handler thread and one of the 16 connection
//! permits for the life of its stream (accepted: the single shared token
//! already grants full control of the pet; providers hold at most one
//! stream each, per the README guidance).
//!
//! Seq semantics: `seq` starts at 1 on the first push after launch and
//! grows by one per event within one fastpets run. Events older than the
//! cap are dropped and their seqs stay unused — a client reconnecting
//! with a cursor below the dropped range sees the gap and heals via the
//! ack cursor. Events that happened while no server ran are lost by
//! design (a click at a dead server is a non-event).

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use fastpets_protocol::{EventKind, PetEventWire, Reaction, SessionCounts};

/// How many events the ring keeps for replay (the plan-11 cap).
pub const EVENT_LOG_CAP: usize = 64;

struct EventLogState {
    /// The newest events, oldest first; never longer than [`EVENT_LOG_CAP`].
    ring: VecDeque<PetEventWire>,
    /// The seq the NEXT push will take (first push after launch → 1).
    next_seq: u64,
}

/// The shared, thread-safe event log. Cheap to clone via [`Arc`]; the
/// bin owns one and shares it with the render-side click callback (push)
/// and every `events.subscribe` stream (read).
pub struct EventLog {
    state: Mutex<EventLogState>,
    cv: Condvar,
}

impl EventLog {
    /// An empty log (cursor 0, no events, seqs starting at 1).
    pub fn new() -> Self {
        Self {
            state: Mutex::new(EventLogState {
                ring: VecDeque::new(),
                next_seq: 1,
            }),
            cv: Condvar::new(),
        }
    }

    /// Record one event: assigns the next seq, drops the oldest entry
    /// over the cap, wakes all readers. Never blocks on a reader.
    pub fn push(&self, kind: EventKind, reaction: Reaction, counts: Option<SessionCounts>) {
        {
            let mut state = self.state.lock().expect("event log mutex");
            let event = PetEventWire {
                seq: state.next_seq,
                kind,
                reaction,
                sessions: counts,
            };
            state.next_seq = state.next_seq.saturating_add(1);
            state.ring.push_back(event);
            if state.ring.len() > EVENT_LOG_CAP {
                state.ring.pop_front();
            }
        }
        // Notify after unlocking (parked readers immediately re-lock).
        self.cv.notify_all();
    }

    /// The reader for one subscription: starts after `cursor` (`None` =
    /// from now, i.e. after the current latest) and hands out events in
    /// order. A cursor ahead of the server (a fastpets restart) is
    /// clamped down to the current latest — it behaves like `None` for
    /// replay purposes: nothing is due, the stream continues live with
    /// the server's fresh seq space, and the ack already reported the
    /// real cursor so the client can resync.
    pub fn reader(self: &Arc<Self>, cursor: Option<u64>) -> EventReader {
        let latest = self.latest_seq();
        let last_delivered = cursor.map_or(latest, |n| n.min(latest));
        EventReader {
            log: Arc::clone(self),
            last_delivered: std::cell::Cell::new(last_delivered),
            delivered_any: std::cell::Cell::new(false),
        }
    }

    /// The current latest seq (0 when nothing was pushed yet) — the
    /// cursor an `events.subscribe` ack reports.
    pub fn cursor(&self) -> u64 {
        self.latest_seq()
    }

    fn latest_seq(&self) -> u64 {
        let state = self.state.lock().expect("event log mutex");
        // next_seq starts at 1, so this is 0 for a fresh log.
        state.next_seq.saturating_sub(1)
    }
}

impl Default for EventLog {
    /// Delegates to [`EventLog::new`] — deliberately NOT derived (a
    /// derived `Default` would build the zeroed state and start seqs
    /// at 0).
    fn default() -> Self {
        Self::new()
    }
}

/// One subscription's view of the [`EventLog`]. NOT `Sync` (interior
/// delivery counters) — a reader lives on exactly one handler thread,
/// which is also the only place it is used.
pub struct EventReader {
    log: Arc<EventLog>,
    /// The last seq handed out (for `reader(None)`: the latest at
    /// construction time — "from now").
    last_delivered: std::cell::Cell<u64>,
    /// False until this reader handed out its first event; `cursor()`
    /// answers the log's current latest until then.
    delivered_any: std::cell::Cell<bool>,
}

impl EventReader {
    /// Block until at least one event is due, then return ALL due events
    /// (the replay drains at once). An empty return means the timeout
    /// passed with nothing due. Spurious wakes re-park until the
    /// deadline; `timeout` of zero answers immediately.
    pub fn wait_next(&self, timeout: Duration) -> Vec<PetEventWire> {
        let deadline = Instant::now() + timeout;
        let mut state = self.log.state.lock().expect("event log mutex");
        loop {
            let last = self.last_delivered.get();
            let due: Vec<PetEventWire> = state
                .ring
                .iter()
                .filter(|event| event.seq > last)
                .cloned()
                .collect();
            if !due.is_empty() {
                self.last_delivered
                    .set(due.last().expect("due is non-empty").seq);
                self.delivered_any.set(true);
                return due;
            }
            let now = Instant::now();
            if now >= deadline {
                return Vec::new();
            }
            let (guard, _) = self
                .log
                .cv
                .wait_timeout(state, deadline - now)
                .expect("event log mutex");
            state = guard;
        }
    }

    /// The seq to pass on a reconnect: the last delivered, or the
    /// current latest when nothing was delivered yet (a cursor that had
    /// moved ahead of the server heals down here too).
    pub fn cursor(&self) -> u64 {
        if self.delivered_any.get() {
            self.last_delivered.get()
        } else {
            self.log.cursor()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    fn counts(blocked: u32) -> Option<SessionCounts> {
        Some(SessionCounts {
            providers: 1,
            running: 1,
            blocked,
            completed: 0,
            idle: 0,
        })
    }

    /// Push `n` events; seqs 1..=n.
    fn push_n(log: &EventLog, n: u64) {
        for i in 0..n {
            log.push(
                EventKind::PetDoubleClick,
                Reaction::Waiting,
                counts(u32::try_from(i).unwrap_or(u32::MAX)),
            );
        }
    }

    /// A fresh log wrapped for `reader()` calls.
    fn new_log() -> Arc<EventLog> {
        Arc::new(EventLog::new())
    }

    #[test]
    fn seq_starts_at_one_and_grows_by_one() {
        let log = new_log();
        assert_eq!(log.cursor(), 0, "a fresh log has cursor 0");
        push_n(&log, 3);
        assert_eq!(log.cursor(), 3);
        // A from-now reader sees nothing of the stored events…
        assert!(log.reader(None).wait_next(Duration::ZERO).is_empty());
        // …a full-replay reader sees seqs 1, 2, 3 in order.
        let events = log.reader(Some(0)).wait_next(Duration::ZERO);
        assert_eq!(
            events.iter().map(|event| event.seq).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        // The events carry the pushed context (last push: blocked=2).
        let last = &events[2];
        assert_eq!(last.kind, EventKind::PetDoubleClick);
        assert_eq!(last.reaction, Reaction::Waiting);
        assert_eq!(last.sessions, counts(2));
    }

    #[test]
    fn replay_from_a_cursor_and_live_continuation() {
        let log = new_log();
        push_n(&log, 3);
        // Replay after seq 2 → only 3.
        let reader = log.reader(Some(2));
        let events = reader.wait_next(Duration::ZERO);
        assert_eq!(
            events.iter().map(|event| event.seq).collect::<Vec<_>>(),
            vec![3]
        );
        // Nothing more due…
        assert!(reader.wait_next(Duration::ZERO).is_empty());
        // …then a live push arrives and the same reader continues in order.
        log.push(EventKind::PetDoubleClick, Reaction::Idle, None);
        let events = reader.wait_next(Duration::ZERO);
        assert_eq!(
            events.iter().map(|event| event.seq).collect::<Vec<_>>(),
            vec![4]
        );
        // The reconnect cursor is the last delivered seq.
        assert_eq!(reader.cursor(), 4);
    }

    #[test]
    fn the_ring_keeps_only_the_newest_cap_events() {
        let log = new_log();
        push_n(&log, u64::try_from(EVENT_LOG_CAP + 6).unwrap());
        assert_eq!(log.cursor(), u64::try_from(EVENT_LOG_CAP + 6).unwrap());
        // A full replay gets exactly the cap events, oldest first — the
        // first 6 were dropped and their seqs stay unused (the gap heals
        // via the cursor).
        let events = log.reader(Some(0)).wait_next(Duration::ZERO);
        assert_eq!(events.len(), EVENT_LOG_CAP);
        let first = u64::try_from(EVENT_LOG_CAP + 6 - EVENT_LOG_CAP + 1).unwrap();
        assert_eq!(events[0].seq, first);
        assert_eq!(
            events.last().expect("non-empty").seq,
            u64::try_from(EVENT_LOG_CAP + 6).unwrap()
        );
    }

    #[test]
    fn a_cursor_ahead_of_the_server_behaves_like_from_now() {
        // The fastpets-restart case: the client's cursor (999_999) is past
        // the server's latest (2). Nothing is due, the stream continues
        // live, and the reader's cursor heals down to the server's.
        let log = new_log();
        push_n(&log, 2);
        let reader = log.reader(Some(999_999));
        assert!(reader.wait_next(Duration::ZERO).is_empty());
        assert_eq!(reader.cursor(), 2, "heals down to the server's latest");
        // The next live push IS due (its seq is fresh in the new space).
        log.push(EventKind::PetDoubleClick, Reaction::Working, None);
        let events = reader.wait_next(Duration::ZERO);
        assert_eq!(
            events.iter().map(|event| event.seq).collect::<Vec<_>>(),
            vec![3]
        );
    }

    #[test]
    fn reader_cursor_before_any_delivery_is_the_current_latest() {
        let log = new_log();
        push_n(&log, 5);
        // From-now reader, nothing delivered yet: the reconnect cursor is
        // the log's latest, not the stale construction-time one.
        let reader = log.reader(None);
        assert_eq!(reader.cursor(), 5);
        log.push(EventKind::PetDoubleClick, Reaction::Idle, None);
        assert_eq!(reader.cursor(), 6, "tracks the live latest until delivery");
        reader.wait_next(Duration::ZERO);
        assert_eq!(reader.cursor(), 6, "pinned to the last delivered after");
    }

    #[test]
    fn readers_are_independent() {
        let log = Arc::new(EventLog::new());
        push_n(&log, 2);
        let a = log.reader(Some(0));
        let b = log.reader(None);
        // a drains the replay; b (from now) sees nothing yet.
        assert_eq!(a.wait_next(Duration::ZERO).len(), 2);
        assert!(b.wait_next(Duration::ZERO).is_empty());
        // A fresh push is due for BOTH (broadcast).
        log.push(EventKind::PetDoubleClick, Reaction::Idle, None);
        assert_eq!(a.wait_next(Duration::ZERO).len(), 1);
        assert_eq!(b.wait_next(Duration::ZERO).len(), 1);
    }

    #[test]
    fn a_pusher_thread_wakes_a_parked_reader() {
        // Order-independent: whether the push lands before the reader
        // parks or wakes it mid-wait, the same assertion holds — exactly
        // one due event with seq 1, delivered well inside the wait.
        let log = Arc::new(EventLog::new());
        let pusher_log = Arc::clone(&log);
        let pusher = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50)); // let the reader park first
            pusher_log.push(EventKind::PetDoubleClick, Reaction::Waiting, None);
        });
        let reader = log.reader(None);
        let events = reader.wait_next(Duration::from_secs(5));
        assert_eq!(
            events.iter().map(|event| event.seq).collect::<Vec<_>>(),
            vec![1],
            "exactly one event, however the push/read interleaved"
        );
        pusher.join().expect("pusher must not panic");
    }
}
