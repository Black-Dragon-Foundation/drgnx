//! Step 5 of the update: wait until the hub has nothing that a restart would cut short (a session in a turn, a job that has
//! not ended). The wait is on the hub's events: the job store announces each commit on the change bus, and the hub tells
//! its subscribers when a session changes, so nothing here looks on a clock. The user's `--wait` is the one deadline.

use std::time::Duration;

/// The hub as the wait needs it: the real connection, or a test's fake.
pub trait BusyHub {
    /// What the hub is busy with now (`status.busy`: session ids and `job:ID`), read at the call.
    fn busy(&mut self) -> villa::Result<Vec<String>>;
    /// The next event the hub sends. False when WITHIN passed without one.
    fn changed(&mut self, within: Duration) -> villa::Result<bool>;
}

/// Wait until the hub is idle: `Ok(Ok(()))`, or `Ok(Err(busy))` with what it was still busy with when WAIT, the user's
/// `--wait`, was used up. TOLD hears the busy set once, the first time it is not empty.
///
/// The only timer is the deadline (`end`), set once from WAIT: it is the user's own bound on how long the update may wait
/// (the hub sends nothing when it stays busy), and it is not a tick: between two events nothing looks at the hub. NOW is
/// the clock that sets it.
pub fn until_idle(
    hub: &mut dyn BusyHub,
    wait: Duration,
    now: &mut dyn FnMut() -> stund::real::Instant,
    told: &mut dyn FnMut(&[String]),
) -> villa::Result<Result<(), Vec<String>>> {
    let end = now() + wait;
    let mut first = true;
    loop {
        let busy = hub.busy()?;
        if busy.is_empty() {
            return Ok(Ok(()));
        }
        if first {
            first = false;
            told(&busy);
        }
        let left = end.duration_since(now());
        if left.is_zero() || !hub.changed(left)? {
            return Ok(Err(busy));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// A hub whose busy set is BUSY, one entry of SEQ for each look; each `changed` is an event (until EVENTS runs out:
    /// then the deadline passed).
    struct Fake {
        seq: VecDeque<Vec<String>>,
        events: u32,
        looks: u32,
        waits: Vec<Duration>,
    }

    impl BusyHub for Fake {
        fn busy(&mut self) -> villa::Result<Vec<String>> {
            self.looks += 1;
            Ok(if self.seq.len() > 1 {
                self.seq.pop_front().unwrap_or_default()
            } else {
                self.seq.front().cloned().unwrap_or_default()
            })
        }

        fn changed(&mut self, within: Duration) -> villa::Result<bool> {
            self.waits.push(within);
            if self.events == 0 {
                return Ok(false);
            }
            self.events -= 1;
            Ok(true)
        }
    }

    fn fake(seq: Vec<Vec<&str>>, events: u32) -> Fake {
        Fake {
            seq: seq
                .into_iter()
                .map(|s| s.into_iter().map(str::to_string).collect())
                .collect(),
            events,
            looks: 0,
            waits: vec![],
        }
    }

    // [D] pure, a clock that never advances (the user, 2026-12-14: the update's wait is on an event, never a tick): the
    // wait ends at the event of the job's end, with the whole `--wait` still left, and the hub is looked at once for each
    // event and no more
    #[test]
    fn the_wait_ends_on_the_job_end_event_and_looks_once_per_event() {
        let t = stund::real::instant();
        let mut hub = fake(vec![vec!["job:a", "s1"], vec!["s1"], vec![]], 5);
        let mut told = vec![];
        let r = until_idle(&mut hub, Duration::from_secs(1800), &mut || t, &mut |b| {
            told.push(b.to_vec())
        })
        .unwrap();
        assert_eq!(r, Ok(()));
        assert_eq!(
            hub.looks, 3,
            "one look at the start, one for each of two events"
        );
        assert_eq!(hub.events, 3, "it used two events, no more");
        assert_eq!(told, vec![vec!["job:a".to_string(), "s1".to_string()]]);
        assert!(
            hub.waits.iter().all(|w| *w == Duration::from_secs(1800)),
            "the clock did not move: all the wait is left each time, {:?}",
            hub.waits
        );
    }

    // [D] pure: a hub that stays busy ends the wait when the deadline passes, naming what it was busy with
    #[test]
    fn a_hub_that_stays_busy_ends_the_wait_at_the_deadline_with_its_busy_set() {
        let t = stund::real::instant();
        let mut hub = fake(vec![vec!["job:a"]], 0);
        let r = until_idle(&mut hub, Duration::from_secs(60), &mut || t, &mut |_| {}).unwrap();
        assert_eq!(r, Err(vec!["job:a".to_string()]));
        assert_eq!(hub.looks, 1);
    }

    // [D] pure: an idle hub is not waited for at all
    #[test]
    fn an_idle_hub_is_not_waited_for() {
        let t = stund::real::instant();
        let mut hub = fake(vec![vec![]], 0);
        let r = until_idle(&mut hub, Duration::from_secs(60), &mut || t, &mut |_| {
            panic!("nothing to tell")
        })
        .unwrap();
        assert_eq!(r, Ok(()));
        assert!(hub.waits.is_empty());
    }
}
