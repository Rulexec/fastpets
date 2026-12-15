//! A std-only counting semaphore — non-blocking acquire only, because the
//! server's concurrency policy is "over cap → immediate close", never
//! queueing (plan 04).

use std::sync::Mutex;

#[derive(Debug)]
pub(crate) struct Semaphore {
    available: Mutex<usize>,
}

impl Semaphore {
    pub(crate) fn new(permits: usize) -> Self {
        Self {
            available: Mutex::new(permits),
        }
    }

    /// Take a permit if one is free; `false` when the cap is reached.
    pub(crate) fn try_acquire(&self) -> bool {
        let mut available = self.available.lock().expect("semaphore lock poisoned");
        if *available == 0 {
            false
        } else {
            *available -= 1;
            true
        }
    }

    /// Return a permit.
    pub(crate) fn release(&self) {
        *self.available.lock().expect("semaphore lock poisoned") += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acquires_up_to_the_cap_then_refuses() {
        let semaphore = Semaphore::new(16);
        for _ in 0..16 {
            assert!(semaphore.try_acquire());
        }
        assert!(!semaphore.try_acquire());
        semaphore.release();
        assert!(semaphore.try_acquire());
        assert!(!semaphore.try_acquire());
    }
}
