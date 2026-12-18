//! Wall time as a store reads it: from the clock it is given. A store waits
//! between its attempts at a contended commit by the pause it is given.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use jiff::Timestamp;

/// Where a store reads wall time: one clock, given to it when it is built.
#[derive(Clone)]
pub struct WallClock(Arc<dyn Fn() -> SystemTime + Send + Sync>);

impl WallClock {
    /// A clock that reads the time from `now`.
    pub fn new(now: impl Fn() -> SystemTime + Send + Sync + 'static) -> Self {
        Self(Arc::new(now))
    }

    pub fn now(&self) -> SystemTime {
        (self.0)()
    }

    /// The time now in UTC.
    pub fn utc(&self) -> Timestamp {
        Timestamp::try_from(self.now()).expect("the wall clock reads a time between -9999 and 9999")
    }
}

impl Default for WallClock {
    fn default() -> Self {
        Self::new(SystemTime::now)
    }
}

/// How a store waits before it tries a contended commit again. The store gives the pause a
/// bound, and the pause returns once the store may try.
#[derive(Clone)]
pub struct Pause(Arc<dyn Fn(Duration) + Send + Sync>);

impl Pause {
    /// A pause that waits as `wait` does within the bound it is given.
    pub fn new(wait: impl Fn(Duration) + Send + Sync + 'static) -> Self {
        Self(Arc::new(wait))
    }

    /// Waits within `bound`.
    pub fn wait(&self, bound: Duration) {
        (self.0)(bound)
    }
}

/// A pause that blocks the calling thread for a random fraction of the bound, so writers that
/// lost one commit to each other do not try again together.
impl Default for Pause {
    fn default() -> Self {
        Self::new(|bound| {
            let (random, _) = uuid::Uuid::new_v4().as_u64_pair();
            std::thread::sleep(bound.mul_f64(random as f64 / u64::MAX as f64));
        })
    }
}

impl std::fmt::Debug for Pause {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Pause")
    }
}

impl std::fmt::Debug for WallClock {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("WallClock")
    }
}
