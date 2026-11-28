//! Ending a long operation early.
//!
//! Fetching a build takes minutes at best, and whoever started it may think
//! better of it. They keep a [`Stop`] and hand a copy to the work; the work
//! looks at it often and ends with [`Error::Stopped`] once it has been asked
//! to. Nothing is lost by that: what has been downloaded stays where it is
//! and is continued the next time.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::error::{Error, Result};

/// A request to end the work it was given to. Copies made with `clone` are
/// the same request, so it can be made from another thread.
#[derive(Debug, Clone, Default)]
pub struct Stop(Arc<AtomicBool>);

impl Stop {
    pub fn new() -> Stop {
        Stop::default()
    }

    /// Ask for the work to end. It ends soon after, not at once.
    pub fn request(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn requested(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    /// [`Error::Stopped`] once the work has been asked to end.
    pub fn check(&self) -> Result<()> {
        if self.requested() { Err(Error::Stopped) } else { Ok(()) }
    }

    /// Wait for `time`, or until asked to stop, whichever comes first.
    pub fn wait(&self, time: Duration) -> Result<()> {
        let until = Instant::now() + time;
        loop {
            self.check()?;
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            std::thread::sleep(left.min(Duration::from_millis(100)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_reaches_every_copy_and_cuts_a_wait_short() {
        let stop = Stop::new();
        let copy = stop.clone();
        assert!(!copy.requested() && copy.check().is_ok());
        assert!(copy.wait(Duration::from_millis(1)).is_ok());

        let started = Instant::now();
        let asker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            stop.request();
        });
        assert!(matches!(copy.wait(Duration::from_secs(60)), Err(Error::Stopped)));
        assert!(started.elapsed() < Duration::from_secs(30), "the wait ended when it was asked to");
        asker.join().unwrap();
        assert!(copy.requested() && matches!(copy.check(), Err(Error::Stopped)));
    }
}
