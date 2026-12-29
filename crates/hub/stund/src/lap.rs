//! A lap: the start of something that has a length, as a time of day (to say when) and an [`Instant`] (to say how long).
//! The phase times of jobs, checks and updates are laps. It reads the installed clock, so a test moves it with
//! [`Manual`](crate::Manual); there is no second clock.

use crate::Instant;

/// When something began and how long it has lasted.
#[derive(Clone, Copy, Debug)]
pub struct Lap {
    wall_s: u64,
    at: Instant,
}

impl Lap {
    /// A lap that begins now.
    pub fn start() -> Lap {
        Lap {
            wall_s: crate::wall()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
            at: Instant::now(),
        }
    }

    /// The time of day at which it began, seconds since the epoch.
    pub fn start_s(&self) -> u64 {
        self.wall_s
    }

    /// How long it has lasted, seconds.
    pub fn secs(&self) -> f64 {
        self.at.elapsed().as_secs_f64()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    /// [D] A lap says the time of day at which it began and how long it has lasted, on the installed clock.
    #[test]
    fn a_lap_has_its_start_as_a_time_of_day_and_its_length() {
        let clock = crate::Manual::with_wall(UNIX_EPOCH + Duration::from_secs(1_000));
        let _on = clock.on_this_thread();
        let lap = Lap::start();
        clock.advance(Duration::from_millis(2_500));
        assert_eq!(lap.start_s(), 1_000);
        assert!((lap.secs() - 2.5).abs() < 1e-9, "{}", lap.secs());
    }

    /// [D] A lap that has not lasted yet is 0 s long.
    #[test]
    fn a_lap_that_just_began_is_zero_long() {
        let clock = crate::Manual::with_wall(UNIX_EPOCH + Duration::from_secs(5));
        let _on = clock.on_this_thread();
        assert_eq!(Lap::start().secs(), 0.0);
    }
}
