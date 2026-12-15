//! Per-peer-IP rolling-window rate limiter (plan 04): 60 requests per 60 s
//! window, peer map capped at 1024 entries with oldest-window eviction.
//!
//! Every request that reaches the limiter is recorded — allowed or not —
//! so unauthenticated garbage still burns the caller's budget. Time is
//! always injected (`now_ms`), never read here.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::Mutex;

/// Rolling window length.
pub const WINDOW_MS: u64 = 60_000;
/// Requests allowed per window.
pub const MAX_REQUESTS: usize = 60;
/// Maximum tracked peers; beyond this the stalest peer is evicted.
pub const PEER_CAP: usize = 1024;

#[derive(Debug, Default)]
struct Peer {
    /// Request timestamps inside the current window, oldest first.
    /// Bounded at `MAX_REQUESTS + 1` entries.
    hits: VecDeque<u64>,
    /// Newest recorded timestamp (for oldest-window eviction).
    last: u64,
}

#[derive(Debug, Default)]
struct Inner {
    peers: HashMap<IpAddr, Peer>,
}

/// Thread-safe rate limiter. Lock is held only briefly per request.
#[derive(Debug)]
pub struct RateLimiter {
    inner: Mutex<Inner>,
    /// Requests allowed per window (the plan-04 budget for `new()`).
    max_requests: usize,
    /// Rolling window length in ms.
    window_ms: u64,
}

impl Default for RateLimiter {
    /// Deliberately NOT derived: the budget lives in fields now.
    fn default() -> Self {
        Self::new()
    }
}

impl RateLimiter {
    /// The plan-04 budget: 60 requests per 60 s per peer.
    pub fn new() -> Self {
        Self::with_budget(MAX_REQUESTS, WINDOW_MS)
    }

    /// A limiter with its own budget (plan 12: `logs.append` has a
    /// separate bucket so log traffic can never starve the pet methods).
    pub fn with_budget(max_requests: usize, window_ms: u64) -> Self {
        Self {
            inner: Mutex::new(Inner {
                peers: HashMap::new(),
            }),
            max_requests,
            window_ms,
        }
    }

    /// Record a request from `ip` at `now_ms` and report whether it is
    /// within budget. Over-budget requests are still recorded (kept as the
    /// newest `max_requests` timestamps) so sustained spam keeps the peer
    /// limited and memory stays bounded.
    pub fn allow(&self, ip: IpAddr, now_ms: u64) -> bool {
        let mut inner = self.inner.lock().expect("rate limiter lock poisoned");
        if !inner.peers.contains_key(&ip) && inner.peers.len() >= PEER_CAP {
            evict_stalest(&mut inner.peers);
        }
        let peer = inner.peers.entry(ip).or_default();
        let cutoff = now_ms.saturating_sub(self.window_ms);
        peer.hits.retain(|t| *t > cutoff);
        peer.hits.push_back(now_ms);
        peer.last = now_ms;
        if peer.hits.len() > self.max_requests {
            peer.hits.pop_front();
            false
        } else {
            true
        }
    }

    /// Number of tracked peers (tests + diagnostics).
    pub fn peer_count(&self) -> usize {
        self.inner
            .lock()
            .expect("rate limiter lock poisoned")
            .peers
            .len()
    }
}

/// Drop the peer whose newest activity is oldest. Ties broken arbitrarily
/// (HashMap iteration order), which is fine: both are equally stale.
fn evict_stalest(peers: &mut HashMap<IpAddr, Peer>) {
    if let Some((&stalest, _)) = peers.iter().min_by_key(|(_, peer)| peer.last) {
        peers.remove(&stalest);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn ip(index: u16) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(192, 0, (index >> 8) as u8, index as u8))
    }

    #[test]
    fn sixty_allowed_sixty_first_limited() {
        let limiter = RateLimiter::new();
        let peer = ip(1);
        for i in 0..MAX_REQUESTS as u64 {
            assert!(limiter.allow(peer, 1_000_000 + i), "request {i}");
        }
        assert!(!limiter.allow(peer, 1_000_000 + MAX_REQUESTS as u64));
        // Still limited on the next attempt.
        assert!(!limiter.allow(peer, 1_000_001 + MAX_REQUESTS as u64));
    }

    #[test]
    fn window_slides_and_recovers() {
        let limiter = RateLimiter::new();
        let peer = ip(2);
        let t0 = 5_000_000u64;
        for i in 0..MAX_REQUESTS as u64 {
            assert!(limiter.allow(peer, t0 + i));
        }
        assert!(!limiter.allow(peer, t0 + 30_000)); // still inside window
        // 61 s after the burst: every old hit expired → allowed again.
        assert!(limiter.allow(peer, t0 + 61_000));
    }

    #[test]
    fn window_boundary_expiry() {
        let limiter = RateLimiter::new();
        let peer = ip(3);
        assert!(limiter.allow(peer, 10_000));
        // At exactly +WINDOW_MS the hit is expired (`> now - window`).
        assert!(limiter.allow(peer, 10_000 + WINDOW_MS));
    }

    #[test]
    fn peers_are_independent() {
        let limiter = RateLimiter::new();
        for _ in 0..MAX_REQUESTS {
            assert!(limiter.allow(ip(4), 1_000));
        }
        assert!(!limiter.allow(ip(4), 1_000));
        assert!(limiter.allow(ip(5), 1_000));
    }

    #[test]
    fn peer_map_is_capped_with_oldest_window_eviction() {
        let limiter = RateLimiter::new();
        // Peer 0 is the stalest (seen at t=1); peers 1..=1024 are fresh.
        assert!(limiter.allow(ip(0), 1));
        for i in 1..=PEER_CAP as u16 {
            assert!(limiter.allow(ip(i), 100));
        }
        assert_eq!(limiter.peer_count(), PEER_CAP);
        // Peer 0 (stalest window) was evicted to make room for later
        // peers — when it returns it gets a fresh budget and someone else
        // (equally stale) is evicted in turn.
        assert!(limiter.allow(ip(0), 200));
        assert_eq!(limiter.peer_count(), PEER_CAP);
    }

    #[test]
    fn over_limit_spam_keeps_peer_limited_and_bounded() {
        let limiter = RateLimiter::new();
        let peer = ip(6);
        for i in 0..10_000u64 {
            let _ = limiter.allow(peer, i);
        }
        assert!(!limiter.allow(peer, 10_000));
        // And memory per peer is bounded (observable only via behavior:
        // recovery still works after the window slides).
        assert!(limiter.allow(peer, 10_000 + WINDOW_MS + 1));
    }

    #[test]
    fn a_custom_budget_is_independent_of_the_default() {
        // The plan-12 log bucket: its own count and its own window.
        let logs = RateLimiter::with_budget(5, 10_000);
        let peer = ip(7);
        for i in 0..5 {
            assert!(logs.allow(peer, 1_000 + i), "request {i}");
        }
        assert!(!logs.allow(peer, 1_005));
        // Inside the short window: still limited (the burst of 1001..=1005
        // is not 10 s old yet); at 11_006 every burst hit has expired
        // (only the recorded limited attempt at 10_000 stays): recovered.
        assert!(!logs.allow(peer, 10_000));
        assert!(!logs.allow(peer, 11_001));
        assert!(logs.allow(peer, 11_006));
        // A separate limiter does not share state with the default one.
        let standard = RateLimiter::new();
        assert!(standard.allow(peer, 1_005));
        assert_eq!(logs.peer_count(), 1);
        assert_eq!(standard.peer_count(), 1);
    }
}
