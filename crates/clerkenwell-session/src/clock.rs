//! Monotonic time as a session measures by it: from the clock its host gives.

use std::sync::Arc;
use std::time::{Duration, Instant};

/// Where a session reads the time it measures durations by. A reading is the
/// time since an origin the clock fixes, and no reading precedes an earlier
/// reading.
#[derive(Clone)]
pub struct MonotonicClock(Arc<dyn Fn() -> Duration + Send + Sync>);

impl MonotonicClock {
    /// A clock that reads the time since its origin from `now`.
    pub fn new(now: impl Fn() -> Duration + Send + Sync + 'static) -> Self {
        Self(Arc::new(now))
    }

    /// The time since the clock's origin.
    pub fn now(&self) -> Duration {
        (self.0)()
    }
}

/// The system's monotonic clock, whose origin is the moment the clock is built.
impl Default for MonotonicClock {
    fn default() -> Self {
        let origin = Instant::now();
        Self::new(move || origin.elapsed())
    }
}

impl std::fmt::Debug for MonotonicClock {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("MonotonicClock")
    }
}
