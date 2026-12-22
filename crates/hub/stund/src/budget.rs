//! A wait's window that counts the time the host ran the waiter, not the time that passed.
//!
//! A wait of 10 s for something outside the process (a child's output, a hub's answer, a test's condition) is a promise
//! about how long the other side may take, not about how long the machine may be away. A host that freezes the whole
//! process for 13 s (a VM pause, a stopped container, a laptop's sleep) makes a plain deadline pass with no work done.
//!
//! A [`Budget`] looks at the waiter every `step`. A look that comes late (more than two steps after the last one) means
//! the host did not run the waiter, and counts as one step. The window is spent only by the time the waiter ran. A hard
//! outer cap ends a wait that is never run, or never charged: [`Budget::OUTER`] times the window of wall time. Then the
//! failure says so ([`Over::HostStalled`]), so nobody reads it as a slow answer.
//!
//! Where a virtual clock is installed ([`within`]) the window is plain virtual time: a test moves it, and no host stalls it.

use std::future::Future;
use std::time::Duration;

use crate::real;

/// Why a [`Budget`] ended the wait.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Over {
    /// The waiter ran for the whole window and what it waited for did not come.
    Window,
    /// The host did not run the waiter: this much time passed and the window was not spent.
    HostStalled { wall: Duration },
}

impl std::fmt::Display for Over {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Over::Window => f.write_str("the window passed"),
            Over::HostStalled { wall } => {
                write!(f, "the host did not run the wait for {} s", wall.as_secs())
            }
        }
    }
}

impl std::error::Error for Over {}

/// The window of a wait, spent by the time the waiter ran. See the module.
#[derive(Clone, Copy, Debug)]
pub struct Budget {
    window: Duration,
    step: Duration,
    ran: Duration,
    wall: Duration,
    last: real::Instant,
}

impl Budget {
    /// How many windows of wall time end a wait that the host never ran.
    pub const OUTER: u32 = 6;

    /// A budget of WINDOW, looked at about every STEP, from now.
    pub fn new(window: Duration, step: Duration) -> Budget {
        Budget {
            window,
            step,
            ran: Duration::ZERO,
            wall: Duration::ZERO,
            last: real::instant(),
        }
    }

    /// A look at the waiter at NOW. CHARGED is false while the thing waited for is busy in a way that is not its answer
    /// (a hub that waits on its disk): that stretch is not charged at all. Gives the time left; zero when the wait is over
    /// ([`Budget::over`] says why).
    pub fn look(&mut self, now: real::Instant, charged: bool) -> Duration {
        self.look_credited(now, charged, Duration::ZERO)
    }

    /// [`Budget::look`] where CREDIT of the stretch since the last look is not charged: the time the thing waited for
    /// wanted to run and the host gave it no CPU (its run-queue delay). A hub that answers late because the machine is
    /// loaded is not slow in its own work; a hub that does not run and does not want to (hung) earns no credit, so the
    /// window still ends it. The credit never makes the stretch cost less than nothing, and the outer cap counts wall time.
    pub fn look_credited(
        &mut self,
        now: real::Instant,
        charged: bool,
        credit: Duration,
    ) -> Duration {
        let gap = now.saturating_duration_since(self.last);
        self.last = now;
        if charged {
            let spent = if gap > self.step * 2 { self.step } else { gap };
            self.ran += spent.saturating_sub(credit);
        }
        // the outer cap counts every stretch, charged or not: a thing that stays busy on its disk ends the wait too
        self.wall += gap;
        if self.wall >= self.window * Self::OUTER {
            Duration::ZERO
        } else {
            self.window.saturating_sub(self.ran)
        }
    }

    /// Why the wait is over, or `None` while time is left.
    pub fn over(&self) -> Option<Over> {
        if self.ran >= self.window {
            Some(Over::Window)
        } else if self.wall >= self.window * Self::OUTER {
            Some(Over::HostStalled { wall: self.wall })
        } else {
            None
        }
    }

    /// The time the waiter has run so far.
    pub fn ran(&self) -> Duration {
        self.ran
    }
}

/// F, or [`Over`] once WINDOW has been spent by the time the waiter ran ([`Budget`]). Under a virtual clock it is plain
/// [`crate::timeout`] on that clock.
pub async fn within<F: Future>(window: Duration, f: F) -> Result<F::Output, Over> {
    if crate::current_provider().is_some() {
        return crate::timeout(window, f).await.map_err(|_| Over::Window);
    }
    let step = (window / 20).clamp(Duration::from_millis(5), Duration::from_millis(250));
    let mut budget = Budget::new(window, step);
    let mut f = Box::pin(f);
    loop {
        if let Ok(out) = real::timeout(step, &mut f).await {
            return Ok(out);
        }
        if budget.look(real::instant(), true).is_zero() {
            return Err(budget.over().unwrap_or(Over::Window));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: fn(u64) -> Duration = Duration::from_millis;

    /// Looks that come on time spend the window as they pass.
    #[test]
    fn looks_on_time_spend_the_window() {
        let mut b = Budget::new(MS(1000), MS(100));
        let t0 = b.last;
        assert_eq!(b.look(t0 + MS(100), true), MS(900));
        assert_eq!(b.look(t0 + MS(250), true), MS(750));
        assert_eq!(b.ran(), MS(250));
        assert_eq!(b.over(), None);
    }

    /// A look that comes after a freeze counts as one step: 13 s of nothing do not spend a 10 s window.
    #[test]
    fn a_freeze_of_the_host_counts_as_one_step() {
        let mut b = Budget::new(Duration::from_secs(10), MS(250));
        let t0 = b.last;
        assert_eq!(b.look(t0 + MS(250), true), MS(9750));
        let left = b.look(t0 + MS(250) + Duration::from_secs(13), true);
        assert_eq!(left, Duration::from_secs(10) - MS(500));
        assert_eq!(b.over(), None);
    }

    /// A stretch the thing waited for was busy on its disk is not charged at all.
    #[test]
    fn an_uncharged_stretch_spends_nothing() {
        let mut b = Budget::new(MS(1000), MS(100));
        let t0 = b.last;
        assert_eq!(b.look(t0 + MS(100), false), MS(1000));
        assert_eq!(b.ran(), Duration::ZERO);
    }

    /// A stretch the thing waited for spent wanting CPU it did not get is credited: only the rest is charged, and a
    /// credit larger than the stretch costs nothing.
    #[test]
    fn a_credited_stretch_is_charged_only_for_the_rest() {
        let mut b = Budget::new(MS(1000), MS(100));
        let t0 = b.last;
        // 100 ms passed, 60 ms of them the thing was starved: 40 ms charged
        assert_eq!(b.look_credited(t0 + MS(100), true, MS(60)), MS(960));
        // a credit beyond the stretch charges nothing, and never gives time back
        assert_eq!(b.look_credited(t0 + MS(200), true, MS(500)), MS(960));
        assert_eq!(b.ran(), MS(40));
        // a late look (the host did not run the waiter) is one step less the credit
        assert_eq!(b.look_credited(t0 + MS(5200), true, MS(30)), MS(960 - 70));
        assert_eq!(b.over(), None);
    }

    /// The outer cap counts wall time whatever the credit: a wait the host never runs still ends.
    #[test]
    fn a_credit_does_not_lift_the_outer_cap() {
        let mut b = Budget::new(Duration::from_secs(10), MS(250));
        let t0 = b.last;
        let mut at = t0;
        let mut ended = false;
        for _ in 0..4 {
            at += Duration::from_secs(20);
            if b.look_credited(at, true, Duration::from_secs(20)).is_zero() {
                ended = true;
                break;
            }
        }
        assert!(
            ended,
            "60 s of wall time end the wait whatever was credited"
        );
        assert!(matches!(b.over(), Some(Over::HostStalled { .. })));
    }

    /// The outer cap counts wall time also while the stretch is not charged: a wait for a thing that stays busy on its
    /// disk still ends (c51-all2: a conformance wait of 30 s ran 3 min, until the stage's guard stopped it, while a thread
    /// of the hub stayed on its disk).
    #[test]
    fn an_uncharged_wait_still_ends_at_the_outer_cap() {
        let mut b = Budget::new(MS(1000), MS(100));
        let mut at = b.last;
        let mut ended = false;
        for _ in 0..61 {
            at += MS(100);
            if b.look(at, false).is_zero() {
                ended = true;
                break;
            }
        }
        assert!(
            ended,
            "6 s of wall time end a 1 s wait that is never charged"
        );
        assert_eq!(b.ran(), Duration::ZERO);
        assert!(matches!(b.over(), Some(Over::HostStalled { .. })));
    }

    /// The window spent by the waiter's own run ends the wait with `Window`.
    #[test]
    fn the_window_spent_ends_the_wait() {
        let mut b = Budget::new(MS(300), MS(100));
        let t0 = b.last;
        assert!(!b.look(t0 + MS(100), true).is_zero());
        assert!(!b.look(t0 + MS(200), true).is_zero());
        assert!(b.look(t0 + MS(300), true).is_zero());
        assert_eq!(b.over(), Some(Over::Window));
    }

    /// A wait the host never runs ends at six windows of wall time, and says so.
    #[test]
    fn a_host_that_never_runs_the_wait_ends_it_at_the_outer_cap() {
        let mut b = Budget::new(Duration::from_secs(10), MS(250));
        let t0 = b.last;
        let mut at = t0;
        let mut ended = false;
        // a look every 20 s: each is late, so each counts as one step (250 ms) of the 10 s window
        for _ in 0..4 {
            at += Duration::from_secs(20);
            if b.look(at, true).is_zero() {
                ended = true;
                break;
            }
        }
        assert!(ended, "60 s of wall time end the wait");
        assert_eq!(
            b.over(),
            Some(Over::HostStalled {
                wall: Duration::from_secs(60)
            })
        );
        assert_eq!(
            b.over().unwrap().to_string(),
            "the host did not run the wait for 60 s"
        );
    }

    /// Under a virtual clock the window is virtual time: advancing it ends the wait with `Window`, at once.
    #[cfg(feature = "test-hooks")]
    #[tokio::test]
    async fn under_a_virtual_clock_the_window_is_virtual_time() {
        let c = crate::Manual::default();
        let waiting = c.scope(within(
            Duration::from_secs(10),
            std::future::pending::<()>(),
        ));
        let driver = async {
            skuld::wait_until_async("the window is set", 10, || async {
                (c.sleepers() == 1).then_some(())
            })
            .await;
            c.advance(Duration::from_secs(10));
        };
        let (out, ()) = tokio::join!(waiting, driver);
        assert_eq!(out, Err(Over::Window));
    }

    /// The answer of F comes through when it is first.
    #[tokio::test]
    async fn the_answer_comes_through() {
        assert_eq!(within(Duration::from_secs(10), async { 7 }).await, Ok(7));
    }
}
