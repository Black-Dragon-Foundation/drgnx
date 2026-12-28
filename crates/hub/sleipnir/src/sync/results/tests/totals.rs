//! test-pattern: sandbox (D) and property (P): the total that the disk plan goes by is never under what the disk holds, with
//! the real register, joins and removals in a temp folder ([`Case`]), while the sizes are read some at a time.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use forseti::disk::freed::ours;
use forseti::disk::policy::DiskPolicy;
use forseti::disk::real::Rates;
use forseti::disk::state::ItemState;
use proptest::prelude::*;

use super::depth::{NAMES, job, tree};
use super::*;
use crate::sync::guard;
use crate::sync::register::epoch_s;

/// The bytes of one file that a build of these rows makes.
const BODY: u64 = 64 << 10;
const LONG: Duration = Duration::from_secs(60);

/// A clock that moves by a minute at every reading: every walk is over its time at once.
struct NoTime(AtomicU64);

impl stund::Provider for NoTime {
    fn sleep(
        &self,
        _d: Duration,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(std::future::ready(()))
    }
    fn now(&self) -> Duration {
        Duration::from_secs(self.0.fetch_add(60, Ordering::SeqCst))
    }
}

impl Case<'_> {
    /// The bytes of the files that the builds made and that are on the disk, each one once.
    fn real(&self) -> u64 {
        let (mut seen, mut sum) = (BTreeSet::new(), 0);
        let mut dirs = vec![self.root.path().join(PARTS)];
        while let Some(dir) = dirs.pop() {
            let all = eitri::fs::read_dir(self.b, &dir).map(|d| d.flatten().collect::<Vec<_>>());
            for e in all.unwrap_or_default() {
                let m = eitri::fs::symlink_metadata(self.b, e.path()).unwrap();
                if m.is_dir() {
                    dirs.push(e.path());
                } else if m.len() >= BODY && seen.insert(m.ino()) {
                    sum += m.len();
                }
            }
        }
        sum
    }

    /// The total that a pass goes by now; none: it judges no total. A limit of nothing is over at every total.
    fn judged(&self) -> Option<u64> {
        let reg = self.reg();
        let none = DiskPolicy {
            quota: Some(0),
            ..reg.policy_or_builtin(1 << 50, forseti::MachineRole::Dedicated)
        };
        let pass = fplan::Pass {
            df: fplan::Df {
                total: 1 << 50,
                avail: 1 << 50,
            },
            trash_pending: 0,
            idle: false,
            now: epoch_s(),
        };
        let pins = fplan::PlanPins::default();
        let (out, short) = guard::plan_pass_noted(&reg, &none, &pass, &pins, &Rates::default());
        (!out.is_empty() || short.is_some()).then(|| ours(&reg.items()))
    }

    /// The rule of these rows, after WHAT.
    fn not_too_low(&self, what: &str) {
        let real = self.real();
        if let Some(total) = self.judged() {
            let items = self.reg().items();
            assert!(total >= real, "{what}: {total} of {real}: {items:?}");
        }
    }

    /// The build N, with FILES files of its own and one that each build writes again.
    fn line(&self, n: usize, files: usize) {
        let body = "x".repeat(BODY as usize);
        let mut names: Vec<String> = (0..files).map(|k| format!("{}-{k}", NAMES[n])).collect();
        names.extend(["again".to_string(), "used-units".to_string()]);
        let files: Vec<(&str, &str)> = names.iter().map(|f| (f.as_str(), body.as_str())).collect();
        self.built(&job(n), &tree(n), &files);
    }

    fn read_all(&self) {
        let mut reg = self.reg();
        while reg.measure(self.b, LONG) > 0 {}
    }
}

/// Two builds in one flat folder, over their two parts.
fn joined(b: &saman::Blocking) -> Case<'_> {
    let c = Case::with_depth(b, stacking(64), 2);
    c.line(0, 6);
    c.line(1, 6);
    c.read_all();
    c.synced();
    let t = c.join(2, &BTreeSet::new()).expect("a result is owed one");
    assert!(t.flat.is_some());
    c
}

// [D] (review of the flat folder, 2026-12-28: 8,192 of 2,621,440 bytes) A join makes the sizes of its folders unknown, and an
// event reads some of them. The total between two of these reads is not used; the one after the last read is right.
#[test]
fn the_total_between_two_reads_after_a_join_is_not_used() {
    saman::entry(|b| {
        let c = joined(b);
        c.not_too_low("the join");
        while c.reg().measure(b, Duration::ZERO) > 0 {
            c.not_too_low("a read");
        }
        let total = c.judged().expect("all sizes are read");
        assert!(total < c.real() + 4 * BODY, "{total} of {}", c.real());
    })
    .unwrap();
}

// [D] (the same review) A flat folder whose size could not be read counts no files for its parts: they count there. When it is
// read again, each file counts once again.
#[test]
fn a_flat_folder_that_cannot_be_read_takes_no_file_out_of_the_total() {
    saman::entry(|b| {
        let c = joined(b);
        let mut reg = c.reg();
        {
            let _clock = stund::on_this_thread(std::sync::Arc::new(NoTime(AtomicU64::new(0))));
            while reg.measure(b, Duration::ZERO) > 0 {}
        }
        let again = |reg: &mut Register, part: &str| {
            let id = item_id(part);
            reg.transition(b, &id, Change::Measuring, epoch_s())
                .unwrap();
        };
        again(&mut reg, "b00.1.target");
        again(&mut reg, "b01.1.target");
        c.read_all();
        assert!(c.judged().is_some());
        c.not_too_low("the flat folder is not readable");
        again(&mut reg, "b01.1.target.flat1");
        c.read_all();
        let total = c.judged().expect("all sizes are read");
        c.not_too_low("the flat folder is read");
        assert!(total < c.real() + 4 * BODY, "{total} of {}", c.real());
    })
    .unwrap();
}

// [D] (the same review) A pass that wants a part which a join reads: the part stays, and so do the results that have it.
#[test]
fn a_part_that_a_join_reads_keeps_its_results() {
    saman::entry(|b| {
        let c = Case::with_depth(b, stacking(64), 2);
        c.line(0, 1);
        c.line(1, 1);
        let part = Part("b00.1.target".into());
        let join = shared_lock(b, &c.dir(&part).join(LOCK)).unwrap();
        let take = || {
            let id = item_id(&part.0);
            guard::remove_one(b, &mut c.reg(), &id, &evict(&id), &|_| Ok(()))
        };
        assert!(take().is_err(), "its lock is held");
        for n in [0, 1] {
            assert!(matches!(c.state(&job(n)), Some(State::Ready { .. })), "{n}");
        }
        drop(join);
        take().unwrap();
        assert_eq!(c.gone(&job(1)), Some(Gone::Evicted));
    })
    .unwrap();
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    // [P] (the same review) Builds, joins, joins that fail, removals of any part, reads of one size, and sizes that were read
    // before the last step: at no point does the plan go by a total under what the disk holds, whatever `serve` opens the
    // register (each step opens it again, as a restart does). With every size read, each file counts once.
    #[test]
    fn no_step_makes_the_total_that_the_plan_uses_too_low(
        steps in prop::collection::vec((0u8..14, any::<u8>()), 1..24),
    ) {
        saman::entry(|b| {
            let mut c = Case::with_depth(b, stacking(64), 3);
            let (mut n, mut early) = (0, None);
            for (step, pick) in steps {
                match step {
                    0..=4 if n < NAMES.len() => {
                        // the rule of the units of this one cannot be read, so its join fails
                        c.prune = (step == 0).then(|| PruneDecl {
                            used: "used-units".into(),
                            key: "(".into(),
                            dirs: vec!["deps".into()],
                        });
                        c.line(n, usize::from(pick % 3));
                        n += 1;
                    }
                    5..=7 => {
                        c.synced();
                        c.join(3, &BTreeSet::new());
                    }
                    8 => {
                        let mut reg = c.reg();
                        let all = reg.states();
                        let kept = |s: &ItemState| matches!(s, ItemState::Kept { .. });
                        let ids: Vec<String> =
                            all.into_iter().filter(|(_, s)| kept(s)).map(|(id, _)| id).collect();
                        if let Some(id) = ids.get(usize::from(pick) % ids.len().max(1)) {
                            guard::remove_one(b, &mut reg, id, &evict(id), &|_| Ok(())).unwrap();
                        }
                    }
                    9 => {
                        c.sweep();
                    }
                    10 => early = Some(c.reg().read_sizes(b, Duration::ZERO)),
                    _ => match early.take() {
                        Some(read) => {
                            c.reg().keep_sizes(b, read);
                        }
                        None => {
                            c.reg().measure(b, Duration::ZERO);
                        }
                    },
                }
                c.not_too_low(&format!("step {step}"));
            }
            c.sweep();
            c.read_all();
            c.not_too_low("the end");
            let parts = c.root.path().join(PARTS);
            let mut seen = eitri::FilesSeen::default();
            let disk = eitri::tree_blocks_once(b, &parts, &|| false, &mut seen).unwrap().bytes;
            let total = ours(&c.reg().items());
            assert!(total <= disk + BODY / 2, "{total} of {disk}: {:?}", c.reg().items());
        })
        .unwrap();
    }
}
