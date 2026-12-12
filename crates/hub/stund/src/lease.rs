//! The only two shapes of a repeated wait (data-flow design P6, P7): a [`Lease`] and a [`Schedule`].
//!
//! A loop that sleeps and looks again is a poll: it is wrong wherever the thing it waits for can announce itself (a store's
//! change on the bus, a child's exit, a socket's close). Two waits are not polls, and they are these types:
//!
//! - a [`Lease`] waits on something that cannot announce itself (a port that does not accept yet, a process of another
//!   user, a file another program writes). It states why in `reason`, has a period and a limit, and ends in a typed
//!   [`Expired`], never by looping on: the owner decides what an expired lease means.
//! - a [`Schedule`] is a job that is due every period by its nature (a backup, a reap, a heartbeat), not a wait for a
//!   state. It states why too, and ends only when its task is dropped.
//!
//! Both read the installed clock ([`crate::sleep`]), so a virtual clock moves them.

use std::time::Duration;

/// A [`Lease`] ran out: what it waited for did not happen within its limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Expired {
    /// What the lease waited for (its stated reason).
    pub reason: &'static str,
    /// How long it waited.
    pub waited: Duration,
}

impl std::fmt::Display for Expired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "gave up waiting for {} after {:?}",
            self.reason, self.waited
        )
    }
}

impl std::error::Error for Expired {}

/// A bounded wait on something that cannot announce itself.
#[derive(Clone, Copy, Debug)]
pub struct Lease {
    reason: &'static str,
    every: Duration,
    limit: Duration,
    waited: Duration,
}

impl Lease {
    /// A lease on REASON: [`Lease::tick`] waits EVERY, and ends in [`Expired`] once LIMIT has been waited.
    pub fn new(reason: &'static str, every: Duration, limit: Duration) -> Lease {
        Lease {
            reason,
            every,
            limit,
            waited: Duration::ZERO,
        }
    }

    /// Whether another tick is allowed.
    fn due(&self) -> Result<(), Expired> {
        if self.waited >= self.limit {
            Err(Expired {
                reason: self.reason,
                waited: self.waited,
            })
        } else {
            Ok(())
        }
    }

    /// Wait one period, then look again; [`Expired`] when the limit was reached before it.
    pub async fn tick(&mut self) -> Result<(), Expired> {
        self.due()?;
        let step = self.step();
        crate::sleep(step).await;
        self.waited += step;
        Ok(())
    }

    /// The next wait: a period, the last one cut to what is left of the limit.
    fn step(&self) -> Duration {
        self.every.min(self.limit.saturating_sub(self.waited))
    }

    /// [`Lease::tick`] on real time, whatever clock is installed: for a test's wait on something outside the clock
    /// ([`crate::real`]).
    pub async fn tick_real(&mut self) -> Result<(), Expired> {
        self.due()?;
        let step = self.step();
        crate::real::sleep(step).await;
        self.waited += step;
        Ok(())
    }

    /// [`Lease::tick_real`] for a thread with no executor: the thread is blocked for real, whatever clock is installed.
    pub fn tick_real_blocking(&mut self) -> Result<(), Expired> {
        self.due()?;
        let step = self.step();
        crate::real::sleep_blocking(step);
        self.waited += step;
        Ok(())
    }

    /// [`Lease::tick`] for a thread with no executor.
    pub fn tick_blocking(&mut self) -> Result<(), Expired> {
        self.due()?;
        let step = self.step();
        crate::sleep_blocking(step);
        self.waited += step;
        Ok(())
    }
}

/// A job due every period by its nature.
#[derive(Clone, Copy, Debug)]
pub struct Schedule {
    reason: &'static str,
    every: Duration,
}

impl Schedule {
    /// A schedule for REASON, due every EVERY.
    pub fn every(reason: &'static str, every: Duration) -> Schedule {
        Schedule { reason, every }
    }

    /// What the job is for.
    pub fn reason(&self) -> &'static str {
        self.reason
    }

    /// Wait until the job is due again.
    pub async fn next(&mut self) {
        crate::sleep(self.every).await;
    }

    /// [`Schedule::next`] for a thread with no executor.
    pub fn next_blocking(&mut self) {
        crate::sleep_blocking(self.every);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] pure: the lease's own accounting, with no wait (the waits read the installed clock)
    #[test]
    fn a_lease_is_expired_once_its_limit_is_waited_and_stays_so() {
        let mut lease = Lease::new("a port", Duration::from_secs(1), Duration::from_secs(3));
        assert!(lease.due().is_ok());
        lease.waited = Duration::from_secs(2);
        assert!(lease.due().is_ok());
        lease.waited = Duration::from_secs(3);
        let e = lease.due().unwrap_err();
        assert_eq!(e.reason, "a port");
        assert_eq!(e.waited, Duration::from_secs(3));
        assert_eq!(lease.due().unwrap_err(), e, "it stays expired");
    }

    // [D] pure: the last period is cut to what is left of the limit
    #[test]
    fn the_last_period_is_cut_to_what_is_left() {
        let mut lease = Lease::new("x", Duration::from_secs(4), Duration::from_secs(6));
        assert_eq!(lease.step(), Duration::from_secs(4));
        lease.waited = Duration::from_secs(4);
        assert_eq!(lease.step(), Duration::from_secs(2));
    }
}
