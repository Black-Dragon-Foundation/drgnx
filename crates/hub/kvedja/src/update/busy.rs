//! Step 5 of the update: wait until the hub has nothing that a restart would cut short (a session in a turn, a job that has
//! not ended). The wait is on the hub's events: the job store announces each commit on the change bus, and the hub tells
//! its subscribers when a session changes, so nothing here looks on a clock. The user's `--wait` is the one deadline.

use std::time::Duration;

/// How long the wait lets pass before it asks again a hub whose answer it could not read.
pub const LOOK_AGAIN: Duration = Duration::from_secs(2);

/// Why the hub is not known to be idle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotIdle {
    /// What the hub names as busy (`status.busy`: session ids and `job:ID`).
    Busy(Vec<String>),
    /// A hub runs, and what it is busy with cannot be read, for this reason. That says nothing about its jobs.
    Unread(String),
}

/// The hub as the wait needs it: the real connection, or a test's fake.
pub trait BusyHub {
    /// What the hub is busy with now (`status.busy`), read at the call; nothing when no hub runs. An error: a hub runs and
    /// did not say it.
    fn busy(&mut self) -> villa::Result<Vec<String>>;
    /// The next event the hub sends. False when WITHIN passed without one. After a failed [`BusyHub::busy`] there is no hub
    /// to send one, and it only lets WITHIN pass.
    fn changed(&mut self, within: Duration) -> bool;
}

/// Wait until the hub is idle: Ok, or why it was not when WAIT, the user's `--wait`, was used up. A hub that does not say
/// what it is busy with is not idle: its jobs can be running. TOLD hears each of the two reasons once, when it is first
/// met.
///
/// The deadline (`end`), set once from WAIT, is the user's own bound on how long the update may wait (the hub sends nothing
/// when it stays busy). It is not a tick: between two events nothing looks at a hub that answers. Only a hub that could not
/// be read is asked again after [`LOOK_AGAIN`], for no event says that it can answer again. NOW is the clock.
pub fn until_idle(
    hub: &mut dyn BusyHub,
    wait: Duration,
    now: &mut dyn FnMut() -> stund::real::Instant,
    told: &mut dyn FnMut(&NotIdle),
) -> Result<(), NotIdle> {
    let end = now() + wait;
    let (mut told_busy, mut told_unread) = (false, false);
    loop {
        let why = match hub.busy() {
            Ok(busy) if busy.is_empty() => return Ok(()),
            Ok(busy) => NotIdle::Busy(busy),
            Err(e) => NotIdle::Unread(e.to_string()),
        };
        let first = match &why {
            NotIdle::Busy(_) => !std::mem::replace(&mut told_busy, true),
            NotIdle::Unread(_) => !std::mem::replace(&mut told_unread, true),
        };
        if first {
            told(&why);
        }
        let left = end.saturating_duration_since(now());
        if left.is_zero() {
            return Err(why);
        }
        match why {
            NotIdle::Busy(_) if !hub.changed(left) => return Err(why),
            NotIdle::Busy(_) => {}
            NotIdle::Unread(_) => {
                hub.changed(left.min(LOOK_AGAIN));
            }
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

        fn changed(&mut self, within: Duration) -> bool {
            self.waits.push(within);
            if self.events == 0 {
                return false;
            }
            self.events -= 1;
            true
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
            told.push(b.clone())
        });
        assert_eq!(r, Ok(()));
        assert_eq!(
            hub.looks, 3,
            "one look at the start, one for each of two events"
        );
        assert_eq!(hub.events, 3, "it used two events, no more");
        assert_eq!(told, [NotIdle::Busy(vec!["job:a".into(), "s1".into()])]);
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
        let r = until_idle(&mut hub, Duration::from_secs(60), &mut || t, &mut |_| {});
        assert_eq!(r, Err(NotIdle::Busy(vec!["job:a".into()])));
        assert_eq!(hub.looks, 1);
    }

    // [D] pure: an idle hub is not waited for at all
    #[test]
    fn an_idle_hub_is_not_waited_for() {
        let t = stund::real::instant();
        let mut hub = fake(vec![vec![]], 0);
        let r = until_idle(&mut hub, Duration::from_secs(60), &mut || t, &mut |_| {
            panic!("nothing to tell")
        });
        assert_eq!(r, Ok(()));
        assert!(hub.waits.is_empty());
    }

    /// A hub whose answers are SAYS in turn, the last one for ever. The clock is the time that its waits took.
    struct Silent {
        says: VecDeque<Result<Vec<String>, &'static str>>,
        passed: std::rc::Rc<std::cell::Cell<Duration>>,
        waits: Vec<Duration>,
    }

    impl BusyHub for Silent {
        fn busy(&mut self) -> villa::Result<Vec<String>> {
            let says = match self.says.len() {
                1 => self.says[0].clone(),
                _ => self.says.pop_front().unwrap(),
            };
            says.map_err(villa::Error::unavailable)
        }

        fn changed(&mut self, within: Duration) -> bool {
            self.waits.push(within);
            self.passed.set(self.passed.get() + within);
            false
        }
    }

    type Said = (Result<(), NotIdle>, Vec<Duration>, Vec<NotIdle>);

    fn wait_for(says: Vec<Result<Vec<String>, &'static str>>, wait: u64) -> Said {
        let passed = std::rc::Rc::new(std::cell::Cell::new(Duration::ZERO));
        let mut hub = Silent {
            says: says.into(),
            passed: passed.clone(),
            waits: vec![],
        };
        let start = stund::real::instant();
        let mut told = vec![];
        let end = until_idle(
            &mut hub,
            Duration::from_secs(wait),
            &mut || start + passed.get(),
            &mut |w| told.push(w.clone()),
        );
        (end, hub.waits, told)
    }

    // [D] pure: a hub that runs and does not say what it is busy with is not idle. It is asked again until the user's bound,
    // and the end has its reason
    #[test]
    fn a_hub_that_cannot_be_read_is_not_idle() {
        let (end, waits, told) = wait_for(vec![Err("the jobs service is away")], 5);
        let Err(NotIdle::Unread(why)) = end else {
            panic!("{end:?}");
        };
        assert!(why.contains("the jobs service is away"), "{why}");
        assert_eq!(waits, [2, 2, 1].map(Duration::from_secs));
        assert_eq!(told.len(), 1, "told once: {told:?}");
    }

    // [D] pure: a hub that answers again is read again: its jobs are waited for, and the wait ends when it is idle
    #[test]
    fn a_hub_that_answers_again_is_read_again() {
        let (end, _, told) = wait_for(vec![Err("late"), Err("late"), Ok(vec![])], 60);
        assert_eq!(end, Ok(()));
        assert_eq!(told.len(), 1);
        let busy = vec!["job:a".to_string()];
        let (end, ..) = wait_for(vec![Err("late"), Ok(busy.clone())], 60);
        assert_eq!(end, Err(NotIdle::Busy(busy)));
    }
}
