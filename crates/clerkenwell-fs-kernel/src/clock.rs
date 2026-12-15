//! Copyright (c) Scott A Dixon
//!
//! Monotonic time as the engine schedules by it. A [`Moment`] is a duration
//! since the process's monotonic origin on Tokio's clock, the clock the engine's
//! timers sleep on, so code that schedules by time takes a moment as an
//! argument and a test hands it any moment it likes, or pauses that clock.

use std::sync::OnceLock;
use std::time::Duration;

use tokio::time::Instant;

pub use clerkenwell_store::clock::{utc_rfc3339, WallClock};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Moment(Duration);

impl Moment {
    /// The first moment, which tests build later moments from.
    pub const ORIGIN: Moment = Moment(Duration::ZERO);

    /// The moment the process is at now.
    pub fn now() -> Self {
        static ORIGIN: OnceLock<Instant> = OnceLock::new();
        Moment(ORIGIN.get_or_init(Instant::now).elapsed())
    }
}

impl Moment {
    /// How long ago this moment was.
    pub fn elapsed(self) -> Duration {
        Moment::now().0.saturating_sub(self.0)
    }

    /// How long until this moment, or nothing when it has passed.
    pub fn remaining(self) -> Duration {
        self.0.saturating_sub(Moment::now().0)
    }

    /// How long after `earlier` this moment is, or nothing when it is not
    /// after it.
    pub fn duration_since(self, earlier: Moment) -> Duration {
        self.0.saturating_sub(earlier.0)
    }
}

impl std::ops::Add<Duration> for Moment {
    type Output = Moment;

    fn add(self, duration: Duration) -> Moment {
        Moment(self.0 + duration)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A moment is as long after an earlier one as was added to it, and no
    /// time at all after a later one.
    #[test]
    fn a_moment_is_after_an_earlier_one_by_what_was_added() {
        let added = Duration::from_secs(5);
        let later = Moment::ORIGIN + added;

        assert_eq!(later.duration_since(Moment::ORIGIN), added);
        assert_eq!(Moment::ORIGIN.duration_since(later), Duration::ZERO);
    }
}
