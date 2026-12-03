//! Process-wide shutdown flag and interruptible sleeps.
//!
//! The rate-limit governor can legitimately want to sleep for tens of minutes
//! (until `x-ratelimit-reset`). Plain `thread::sleep` retries after `EINTR`, so
//! a signal handler alone cannot stop the daemon promptly — `sv restart` would
//! hang until the sleep expired. Every long sleep in this program goes through
//! here and checks the flag in short chunks instead.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

static STOP: OnceLock<Arc<AtomicBool>> = OnceLock::new();

/// The shared flag. `signal_hook` needs an `Arc<AtomicBool>`, so the global is
/// stored that way and every reader goes through this accessor.
pub fn flag() -> &'static Arc<AtomicBool> {
    STOP.get_or_init(|| Arc::new(AtomicBool::new(false)))
}

pub fn requested() -> bool {
    STOP.get().is_some_and(|f| f.load(Ordering::Relaxed))
}

/// Only used by tests: production code stores into `flag()` from the signal
/// handler, which `signal_hook` owns.
#[cfg(test)]
pub fn request() {
    flag().store(true, Ordering::Relaxed);
}

/// Sleeps for `d`, returning early when shutdown is requested.
/// Returns true if a stop was requested.
pub fn sleep(d: Duration) -> bool {
    let mut left = d;
    while left > Duration::ZERO {
        if requested() {
            return true;
        }
        let step = left.min(Duration::from_secs(5));
        std::thread::sleep(step);
        left -= step;
    }
    requested()
}

pub fn sleep_secs(secs: u64) -> bool {
    sleep(Duration::from_secs(secs))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_roundtrip() {
        assert!(!requested());
        request();
        assert!(requested());
        assert!(sleep(Duration::from_secs(0)));
        // Leave the global flag clear for other tests in this binary.
        flag().store(false, Ordering::Relaxed);
    }
}
