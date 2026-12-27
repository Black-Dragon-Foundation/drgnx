//! Time as scheduled transitions (runners rebuild, item 7): a job's deadline, its time box while frozen and its stop wait
//! are each a time the store knows ([`Store::next_due`]), kept as the job's `due_at` beside its phase in the same write. (A
//! detached attempt's grace is not one of them: the attempt protocol holds it and ends it.) The
//! queue sleeps until the earliest, then asks the store to run what is due ([`Store::run_due`]): [`Event::Clock`] goes to
//! the jobs whose time has come, never to every live job on every tick. A job whose time has not come is not looked at.

use super::store::Store;
use super::transition::{Ctx, Effect, Event};

impl Store {
    /// When the earliest time any job waits for comes (a ready job's deadline, a frozen job's time box, a stop's wait);
    /// none when no job waits for a time.
    pub fn next_due(&self) -> Option<u64> {
        self.jobs
            .values()
            .filter_map(|e| e.due)
            .min()
            .map(|t| t.max(0) as u64)
    }

    /// The clock reached CTX's now: [`Event::Clock`] to each job whose time has come (and to no other), each in its own
    /// transaction; what they cause.
    pub fn run_due(&mut self, ctx: &Ctx) -> villa::Result<Vec<(String, Effect)>> {
        let due: Vec<String> = self
            .jobs
            .iter()
            .filter(|(_, e)| e.due.is_some_and(|d| d <= ctx.now as i64))
            .map(|(id, _)| id.clone())
            .collect();
        let mut out = vec![];
        for id in due {
            out.extend(self.apply(&id, Event::Clock, ctx)?);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::super::phase::{Phase, Site, Stop, Why};
    use super::super::testkit::*;
    use super::super::transition::Event;
    use super::*;
    use forseti::WaitReason;
    use proptest::prelude::*;

    fn unreachable_runner() -> Why {
        Why::Machines(vec![
            refusal(
                "r1",
                WaitReason::DesktopUnreachable { since: 0 },
                super::super::phase::Class::Transient,
            ),
            refusal(
                "local",
                WaitReason::Pinned("local".into()),
                super::super::phase::Class::Never,
            ),
        ])
    }

    fn stop(at: u64) -> Event {
        Event::Stop(Stop {
            by: "you".into(),
            at,
        })
    }

    // [D] pure (a file): each time is the job's own, and the earliest is the queue's next wake; a detached job has none
    #[test]
    fn the_next_due_time_is_the_earliest_deadline_or_stop_wait_and_never_a_grace() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(b, dir.path());
            assert_eq!(s.next_due(), None, "no job waits for a time");
            // xj0 waits on a machine that may come back: it ends once the clock is past its deadline (its entry's + the
            // limit)
            s.submit(job("xj0", &[]), &ctx(100)).unwrap();
            s.apply("xj0", Event::Waits(unreachable_runner()), &ctx(100))
                .unwrap();
            assert_eq!(s.next_due(), Some(100 + LIMIT_S + 1));
            // xj1 is detached: its grace is the attempt protocol's, never a time of the store
            s.submit(job("xj1", &[]), &ctx(100)).unwrap();
            s.apply("xj1", placed(Site::Runner("r1".into()), 1, 110), &ctx(110))
                .unwrap();
            s.apply("xj1", Event::LinkLost { runs_on: true }, &ctx(120))
                .unwrap();
            assert_eq!(s.next_due(), Some(100 + LIMIT_S + 1));
            s.apply("xj1", Event::Clock, &ctx(1_000_000)).unwrap();
            assert!(
                matches!(s.get("xj1").unwrap().phase, Phase::Detached { .. }),
                "no clock ends a grace"
            );
            // xj2 is stopping on a runner since 130: its end is awaited until 130 + 30
            s.submit(job("xj2", &[]), &ctx(100)).unwrap();
            s.apply("xj2", placed(Site::Runner("r1".into()), 1, 125), &ctx(125))
                .unwrap();
            s.apply("xj2", stop(130), &ctx(130)).unwrap();
            assert_eq!(s.next_due(), Some(160));
            // and what is due is read back after a restart
            assert_eq!(reload(b, dir.path()).next_due(), Some(160));
        })
        .unwrap();
    }

    // [D] pure (a file): only the jobs whose time has come are looked at
    #[test]
    fn run_due_gives_the_clock_to_the_jobs_that_are_due_and_to_no_other() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(b, dir.path());
            s.submit(job("xj0", &[]), &ctx(100)).unwrap();
            s.apply("xj0", Event::Waits(unreachable_runner()), &ctx(100))
                .unwrap();
            s.submit(job("xj1", &[]), &ctx(100)).unwrap();
            s.apply("xj1", placed(Site::Runner("r1".into()), 1, 110), &ctx(110))
                .unwrap();
            s.apply("xj1", stop(120), &ctx(120)).unwrap();
            let before = s.jobs();
            assert!(s.run_due(&ctx(149)).unwrap().is_empty(), "nothing is due");
            assert_eq!(s.jobs(), before, "no job was touched");
            // the stop wait of xj1 ends at 150; xj0's deadline is an hour away
            let fx = s.run_due(&ctx(150)).unwrap();
            assert!(
                fx.iter()
                    .any(|(j, e)| j == "xj1" && matches!(e, Effect::Ended(_))),
                "{fx:?}"
            );
            assert!(s.get("xj1").unwrap().phase.ended().is_some());
            assert!(
                matches!(s.get("xj0").unwrap().phase, Phase::Ready { .. }),
                "xj0 is not due"
            );
            assert_eq!(s.next_due(), Some(100 + LIMIT_S + 1));
            assert!(s.run_due(&ctx(100 + LIMIT_S)).unwrap().is_empty());
            s.run_due(&ctx(100 + LIMIT_S + 1)).unwrap();
            assert!(s.get("xj0").unwrap().phase.ended().is_some());
            assert_eq!(s.next_due(), None);
            assert!(s.run_due(&ctx(100 + LIMIT_S + 2)).unwrap().is_empty());
        })
        .unwrap();
    }

    #[derive(Clone, Debug)]
    enum Op {
        Submit(u8),
        Wait(u8),
        Place(u8, bool),
        Lose(u8),
        Stop(u8),
        Advance(u64),
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            (0u8..4).prop_map(Op::Submit),
            (0u8..4).prop_map(Op::Wait),
            (0u8..4, any::<bool>()).prop_map(|(i, l)| Op::Place(i, l)),
            (0u8..4).prop_map(Op::Lose),
            (0u8..4).prop_map(Op::Stop),
            (1u64..2000).prop_map(Op::Advance),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]
        // [D] property: running only what is due is the same as giving the clock to every live job (the poll it
        // replaces), whatever the sequence; and after the clock moves, nothing due is left
        #[test]
        fn running_what_is_due_equals_the_clock_to_every_job(
            ops in proptest::collection::vec(op(), 1..24)
        ) {
            let a_dir = tempfile::tempdir().unwrap();
            let b_dir = tempfile::tempdir().unwrap();
            let mut polled = opened(a_dir.path());
            let mut due = opened(b_dir.path());
            let mut now = 100u64;
            for op in ops {
                let id = |i: u8| format!("xj{i}");
                for s in [&mut polled, &mut due] {
                    match &op {
                        Op::Submit(i) => {
                            if s.get(&id(*i)).is_none() {
                                s.submit(job(&id(*i), &[]), &ctx(now)).unwrap();
                            }
                        }
                        Op::Wait(i) => {
                            tried(s, &id(*i), Event::Waits(unreachable_runner()), &ctx(now));
                        }
                        Op::Place(i, local) => {
                            let site = if *local { Site::Local } else { Site::Runner("r1".into()) };
                            let n = s.get(&id(*i)).map_or(1, |j| j.attempt + 1);
                            tried(s, &id(*i), placed(site, n, now), &ctx(now));
                        }
                        Op::Lose(i) => {
                            tried(s, &id(*i), Event::LinkLost { runs_on: true }, &ctx(now));
                        }
                        Op::Stop(i) => {
                            tried(s, &id(*i), stop(now), &ctx(now));
                        }
                        Op::Advance(_) => {}
                    }
                }
                if let Op::Advance(dt) = op {
                    now += dt;
                    for j in polled.live() {
                        tried(&mut polled, &j.id, Event::Clock, &ctx(now));
                    }
                    due.run_due(&ctx(now)).unwrap();
                    // nothing is left that the clock would change
                    prop_assert!(due.next_due().is_none_or(|n| n > now));
                }
                prop_assert_eq!(polled.jobs(), due.jobs());
            }
        }
    }
}
