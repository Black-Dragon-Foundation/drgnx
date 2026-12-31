//! test-pattern: sandbox (D) and property (P): the total that the disk plan goes by is never under what the disk holds, with
//! the real register, joins and removals in a temp folder ([`Case`]), while the sizes are read some at a time.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use forseti::disk::freed::ours;
use forseti::disk::policy::DiskPolicy;
use forseti::disk::real::Rates;
use forseti::disk::state::Event;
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
        self.real_but(&[])
    }

    /// [`Case::real`] with no look into the folders WRITES.
    fn real_but(&self, writes: &[PathBuf]) -> u64 {
        let (mut seen, mut sum) = (BTreeSet::new(), 0);
        let mut dirs = vec![self.root.path().join(PARTS)];
        while let Some(dir) = dirs.pop() {
            if writes.contains(&dir) {
                continue;
            }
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
        self.not_too_low_but(&[], what);
    }

    /// [`Case::not_too_low`], but for the files in the folders WRITES.
    fn not_too_low_but(&self, writes: &[PathBuf], what: &str) {
        let real = self.real_but(writes);
        // while a size is not read the plan goes by the sum of what is known: it may be low, and a low sum removes
        // less, never more (2026-12-31: unread sizes held a full disk's budgets)
        if !self.reg().unread().is_empty() {
            return;
        }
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

// [D] (the second review of the flat folder, 2026-12-28) A job that only reads a result changes no size of a closed part.
#[test]
fn a_reader_makes_no_closed_part_unread() {
    saman::entry(|b| {
        let c = joined(b);
        c.read_all();
        assert!(c.reg().unread().is_empty(), "the setup");
        let s = c.over("t", &job(1), &tree(1)).unwrap();
        let mut unread = c.reg().unread();
        unread.remove(&item_id("t.1.target"));
        assert!(unread.is_empty(), "after a reader's start: {unread:?}");
        drop(s);
    })
    .unwrap();
}

// [D] (the same review: no limit was judged while tests ran) Jobs that start between two reads do not keep the total unknown.
#[test]
fn jobs_that_start_between_two_reads_leave_a_total() {
    saman::entry(|b| {
        let c = Case::with_depth(b, stacking(64), 8);
        for n in 0..3 {
            c.line(n, 1);
        }
        c.read_all();
        assert!(c.reg().unread().is_empty(), "the setup");
        let mut known = 0;
        for k in 0..20 {
            let s = c.over(&format!("t{k}"), &job(2), &tree(2)).unwrap();
            c.reg().measure(b, Duration::ZERO);
            c.reg().measure(b, Duration::ZERO);
            known += usize::from(c.reg().unread().is_empty());
            assert!(!c.end(s, Ending::Passed, &tree(2)));
            c.sweep();
        }
        assert!(known > 0, "no total in 20 rounds");
    })
    .unwrap();
}

// [D] (the same review) A use of a flat folder that cannot be read leaves the sizes of the older parts.
#[test]
fn a_reader_of_an_unreadable_flat_folder_leaves_the_older_parts() {
    saman::entry(|b| {
        let c = joined(b);
        while c.read_too_long() > 0 {}
        c.read_all();
        assert!(c.reg().unread().is_empty(), "the setup");
        let s = c.over("t", &job(1), &tree(1)).unwrap();
        // the event that follows the start reads the flat folder, and cannot
        c.read_too_long();
        let unread = c.reg().unread();
        assert!(
            !unread.contains(&item_id("b00.1.target")),
            "a part that the reader does not use: {unread:?}"
        );
        drop(s);
    })
    .unwrap();
}

// [D] (the same review) A flat folder that is read again, and is still not readable, changes nothing for the parts under it.
#[test]
fn a_flat_folder_that_stays_unreadable_makes_no_part_unread() {
    saman::entry(|b| {
        let c = joined(b);
        while c.read_too_long() > 0 {}
        c.read_all();
        let flat = item_id("b01.1.target.flat1");
        let again = c.reg().transition(b, &flat, Change::Measuring, epoch_s());
        again.unwrap();
        assert_eq!(c.read_too_long(), 1);
        assert!(c.reg().unread().is_empty(), "{:?}", c.reg().unread());
    })
    .unwrap();
}

// [D] (the same review: all limits stayed off) The folder of a join that failed is in the trash, and the trash could not be
// emptied: it has a size, and each of its files counts once.
#[test]
fn a_half_folder_that_stays_in_the_trash_has_a_size() {
    saman::entry(|b| {
        let mut c = Case::with_depth(b, stacking(64), 2);
        c.line(0, 1);
        c.prune = Some(bad_rule());
        c.line(1, 1);
        c.synced();
        let tried = c.join(2, &BTreeSet::new()).expect("a result is owed one");
        assert_eq!(tried.flat, None, "the setup");
        let half = item_id("b01.1.target.flat1");
        guard::trash(b, &mut c.reg(), &half, &evict(&half)).unwrap();
        c.read_all();
        assert!(c.reg().unread().is_empty(), "{:?}", c.reg().unread());
        // it is read where its files are now, not at the path that they left
        let size = c.reg().get(&half).unwrap().0.bytes;
        assert!(size >= BODY, "{size}");
        c.not_too_low("the half folder is in the trash");
        let total = c.judged().expect("all sizes are read");
        assert!(total < c.real() + 4 * BODY, "{total} of {}", c.real());
    })
    .unwrap();
}

// [D] (2026-12-28) The name of a folder that is still in the trash is not given to the next flat folder: the restart finishes
// that removal by the name, and would take the new folder with all its files.
#[test]
fn the_name_of_a_folder_in_the_trash_is_not_given_again() {
    saman::entry(|b| {
        let c = Case::with_depth(b, stacking(64), 2);
        c.line(0, 1);
        c.line(1, 1);
        c.synced();
        let half = Part("b01.1.target.flat1".into());
        put(b, &c.dir(&half).join("files/half"), "x");
        let id = item_id(&half.0);
        let mut reg = c.reg();
        reg.reconcile(b);
        guard::trash(b, &mut reg, &id, &evict(&id)).unwrap();
        let t = c.join(2, &BTreeSet::new()).expect("a result is owed one");
        assert!(t.flat.is_some(), "{t:?}");
        guard::restart(b, &mut c.reg());
        let s = c.over("t", &job(1), &tree(1)).unwrap();
        assert!(c.sees(&s, "a-0").is_some(), "{:?}", c.folders());
    })
    .unwrap();
}

// [D] (the third review of the flat folder, 2026-12-28) A read of a part began while its build wrote, and ended after the build. Its
// size is that of the half part, so it does not go on record, whatever the end of the build was.
#[test]
fn a_size_read_while_the_build_wrote_is_not_kept_after_its_end() {
    saman::entry(|b| {
        let endings = [Ending::Passed, Ending::Red, Ending::Cut];
        for (n, ending) in endings.into_iter().enumerate() {
            let c = Case::with_depth(b, stacking(64), 8);
            let s = c.start(&job(0), &tree(0), &Want::Build).unwrap();
            let own = item_id(&s.own.0);
            let mut reg = c.reg();
            let read = reg.read_sizes(b, LONG);
            c.write(&s, "a", &"x".repeat(BODY as usize));
            c.end(s, ending, &tree(0));
            reg.keep_sizes(b, read).unwrap();
            assert!(c.reg().unread().contains(&own), "{n}");
            c.read_all();
            assert!(c.judged().is_some(), "{n}");
            c.not_too_low(&format!("ending {n}"));
        }
    })
    .unwrap();
}

// [D] (the same review) The end of a job that only read a result: it wrote in its own part too.
#[test]
fn a_size_read_while_a_reader_wrote_is_not_kept_after_its_end() {
    saman::entry(|b| {
        let c = Case::with_depth(b, stacking(64), 8);
        c.line(0, 1);
        let s = c.over("t", &job(0), &tree(0)).unwrap();
        let own = item_id(&s.own.0);
        let read = c.reg().read_sizes(b, LONG);
        c.write(&s, "a", &"x".repeat(BODY as usize));
        assert!(!c.end(s, Ending::Passed, &tree(0)));
        c.reg().keep_sizes(b, read).unwrap();
        assert!(c.reg().unread().contains(&own));
    })
    .unwrap();
}

// [D] (the same day) The runner died, and the jobs ended with no record of it. The start of the runner makes the size of all that
// a job may have written in unknown; a closed part keeps its size.
#[test]
fn the_start_of_the_runner_reads_what_jobs_wrote_in_again() {
    saman::entry(|b| {
        let c = Case::with_depth(b, stacking(64), 8);
        c.line(0, 1);
        let builds = c.start(&job(1), &tree(1), &Want::Build).unwrap();
        let reads = c.over("t", &job(0), &tree(0)).unwrap();
        let mut want = BTreeSet::from([&builds, &reads].map(|s| item_id(&s.own.0)));
        let mut reg = c.reg();
        for (id, kind) in [
            ("slots/x", ItemKind::Slot),
            ("slots-target/x", ItemKind::BuildDir),
            ("cache/x", ItemKind::Cache),
            ("jobs/x", ItemKind::JobFolder),
        ] {
            put(b, &c.root.path().join(id).join("one"), "1");
            reg.add(b, item(id, kind), Path::new(id)).unwrap();
            want.insert(id.to_string());
        }
        c.read_all();
        assert!(c.reg().unread().is_empty(), "the setup");
        drop((builds, reads));
        guard::restart(b, &mut c.reg());
        assert_eq!(c.reg().unread(), want);
    })
    .unwrap();
}

// [D] (the same day) The end of a build could not be written, and its part cannot be removed yet: it is read again.
#[test]
fn a_build_with_no_recorded_end_whose_part_stays_is_read_again() {
    saman::entry(|b| {
        let c = Case::with_depth(b, stacking(64), 8);
        let s = c.start(&job(0), &tree(0), &Want::Build).unwrap();
        let own = item_id(&s.own.0);
        c.read_all();
        c.write(&s, "a", &"x".repeat(BODY as usize));
        drop(s);
        // no folder can move to the trash
        put(b, &c.root.path().join("trash"), "a file");
        assert!(c.sweep().failed, "the setup");
        assert!(c.reg().unread().contains(&own));
    })
    .unwrap();
}

// [D] (the third review) The parts under a flat folder that could not be read go: only the flat folder has their files now, so it
// is read again.
#[test]
fn an_unreadable_flat_folder_is_read_again_when_a_part_under_it_goes() {
    saman::entry(|b| {
        let c = joined(b);
        while c.read_too_long() > 0 {}
        c.read_all();
        c.not_too_low("the setup");
        for part in ["b00.1.target", "b01.1.target"] {
            let id = item_id(part);
            guard::remove_one(b, &mut c.reg(), &id, &evict(&id), &|_| Ok(())).unwrap();
        }
        let flat = item_id("b01.1.target.flat1");
        assert!(c.reg().unread().contains(&flat));
        c.read_all();
        assert!(c.judged().is_some());
        c.not_too_low("the parts are gone");
    })
    .unwrap();
}

// [D] (the same review) Two reads at one time: one could not read the flat folder and is on record first. The other one took the
// files of the flat folder out of the parts' sizes, so these are not kept.
#[test]
fn the_sizes_that_go_by_a_flat_folder_are_kept_only_with_its_own() {
    saman::entry(|b| {
        let c = joined(b);
        while c.read_too_long() > 0 {}
        c.read_all();
        let parts = ["b00.1.target", "b01.1.target"].map(item_id);
        let mut reg = c.reg();
        for id in parts.iter().chain([&item_id("b01.1.target.flat1")]) {
            reg.transition(b, id, Change::Measuring, epoch_s()).unwrap();
        }
        let read = reg.read_sizes(b, LONG);
        assert_eq!(c.read_too_long(), 1, "the flat folder is the first");
        reg.keep_sizes(b, read).unwrap();
        let unread = c.reg().unread();
        assert!(parts.iter().all(|p| unread.contains(p)), "{unread:?}");
        c.read_all();
        c.not_too_low("the end");
    })
    .unwrap();
}

// [D] (the same review) The register lost the item of a flat folder, and a look at the runner folder finds it again: the parts under
// it give up the files that it counts now.
#[test]
fn a_flat_folder_that_is_found_makes_the_parts_under_it_unread() {
    saman::entry(|b| {
        let c = joined(b);
        let mut reg = c.reg();
        reg.remove(b, &item_id("b01.1.target.flat1")).unwrap();
        c.read_all();
        assert!(c.reg().unread().is_empty(), "the setup");
        reg.reconcile(b);
        c.read_all();
        c.not_too_low("the end");
        let total = c.judged().expect("all sizes are read");
        assert!(total < c.real() + 4 * BODY, "{total} of {}", c.real());
    })
    .unwrap();
}

/// A read of an item of KIND begins, then its folder grows and EVENT is told to the register, then the read ends. The item after
/// that.
fn met(
    b: &saman::Blocking,
    (kind, making): (ItemKind, bool),
    event: impl Fn(&mut Register, &str, &Change),
) -> DiskItem {
    let c = Case::new(b, stacking(8));
    let (id, mut reg) = ("outputs/x", c.reg());
    let add = Change::Add {
        item: item(id, kind),
        rel: id.into(),
        making,
    };
    reg.transition(b, id, add.clone(), 1).unwrap();
    put(b, &c.root.path().join(id).join("one"), "1");
    let read = reg.read_sizes(b, LONG);
    assert_eq!(read.len(), 1, "the setup");
    let body = "x".repeat(BODY as usize);
    put(b, &c.root.path().join(id).join("two"), &body);
    event(&mut reg, id, &add);
    reg.keep_sizes(b, read).unwrap();
    reg.get(id).unwrap().0
}

// [D] (the same review) An item that was forgotten and made again has no size from before.
#[test]
fn a_size_read_before_an_item_was_made_again_is_not_kept() {
    saman::entry(|b| {
        let i = met(b, (ItemKind::Output, false), |reg, id, add| {
            reg.remove(b, id).unwrap();
            reg.transition(b, id, add.clone(), 2).unwrap();
        });
        assert!(!i.sizing.settled(), "{i:?}");
    })
    .unwrap();
}

// [D] (the same review) A build starts to write in a folder that has an item.
#[test]
fn a_size_read_before_a_build_took_the_folder_is_not_kept() {
    saman::entry(|b| {
        let i = met(b, (ItemKind::Output, false), |reg, id, add| {
            reg.transition(b, id, add.clone(), 2).unwrap();
        });
        assert!(!i.sizing.settled(), "{i:?}");
    })
    .unwrap();
}

// [D] (the same review) A job uses a folder that jobs write in.
#[test]
fn a_size_read_before_a_job_used_the_folder_is_not_kept() {
    saman::entry(|b| {
        let i = met(b, (ItemKind::Cache, false), |reg, id, _| {
            reg.touch(b, id, 2).unwrap();
        });
        assert!(!i.sizing.settled(), "{i:?}");
    })
    .unwrap();
}

// [D] (the same review) The folder of an item is whole only when it is made.
#[test]
fn a_size_read_while_an_item_was_made_is_not_kept() {
    saman::entry(|b| {
        let i = met(b, (ItemKind::Artifact, true), |reg, id, _| {
            let made = Change::State(Event::Made);
            reg.transition(b, id, made, 2).unwrap();
        });
        assert!(!i.sizing.settled(), "{i:?}");
    })
    .unwrap();
}

// [D] (the same review) The files move to the trash while a read walks the path that they leave. A size that is on record stays: the
// same files are in the trash.
#[test]
fn a_size_read_while_the_files_went_to_the_trash_is_not_kept() {
    saman::entry(|b| {
        let to_trash = |reg: &mut Register, id: &str| {
            for e in [Event::Plan(evict(id)), Event::Renamed("trash/1".into())] {
                reg.transition(b, id, Change::State(e), 2).unwrap();
            }
        };
        let i = met(b, (ItemKind::Output, false), |reg, id, _| to_trash(reg, id));
        assert!(!i.sizing.settled(), "{i:?}");
        let i = met(b, (ItemKind::Output, false), |reg, id, _| {
            reg.measure(b, LONG);
            to_trash(reg, id);
        });
        assert!(i.sizing.settled() && i.bytes >= BODY, "{i:?}");
    })
    .unwrap();
}

// [D] (the fourth review, 2026-12-28) A read that meets the move of the files finds none of them, before the move to the trash is
// done. That is no size, also when the read ends before the move does. A size that is on record stays.
#[test]
fn a_size_read_inside_a_move_to_the_trash_is_not_kept() {
    saman::entry(|b| {
        for ends in [false, true] {
            let c = Case::with_depth(b, stacking(64), 8);
            c.line(0, 1);
            c.removed_while_read(0, ends);
            c.line(1, 1);
            c.read_all();
            c.removed_while_read(0, ends);
        }
    })
    .unwrap();
}

// [D] (the same review) A folder is set aside, and a read begins between the record of its new place and the rename: there is no
// folder there yet, which reads as nothing.
#[test]
fn a_size_read_before_a_folder_is_set_aside_is_not_kept() {
    saman::entry(|b| {
        for ends in [false, true] {
            let c = Case::new(b, stacking(8));
            let (id, mut reg) = ("jobs/x", c.reg());
            let body = "x".repeat(BODY as usize);
            put(b, &c.root.path().join(id).join("one"), &body);
            reg.add(b, item(id, ItemKind::JobFolder), Path::new(id))
                .unwrap();
            // it has bytes on record, and is unread since
            c.read_all();
            reg.touch(b, id, 2).unwrap();
            let mut read = vec![];
            guard::set_aside_between(b, &mut reg, id, &mut || {
                read = c.reg().read_sizes(b, LONG);
                if ends {
                    c.reg().keep_sizes(b, std::mem::take(&mut read)).unwrap();
                }
            })
            .unwrap();
            c.reg().keep_sizes(b, read).unwrap();
            assert_eq!(c.reg().unread().len(), 1, "ends: {ends}");
            c.read_all();
            let items = c.reg().items();
            assert!(items.iter().all(|i| i.bytes >= BODY), "{items:?}");
        }
    })
    .unwrap();
}

// [D] (the same review) An older build of drgnx wrote the register: it knows no change numbers, and its sizes do not go by the
// flat folders. The start of the runner reads every part again, once.
#[test]
fn the_sizes_of_a_build_without_change_numbers_are_read_again() {
    saman::entry(|b| {
        let c = joined(b);
        c.read_all();
        let parts: BTreeSet<String> = c.reg().items().into_iter().map(|i| i.id).collect();
        guard::restart(b, &mut c.reg());
        assert!(c.reg().unread().is_empty(), "closed parts keep their sizes");
        let file = c.root.path().join(crate::sync::register::FILE);
        let text = eitri::read_string(b, &file, eitri::SMALL_FILE).unwrap();
        let mut v: serde_json::Value = serde_json::from_str(&text).unwrap();
        v.as_object_mut().unwrap().remove("change_seq");
        for it in v["items"].as_array_mut().unwrap() {
            it.as_object_mut().unwrap().remove("changed");
        }
        let older = serde_json::to_vec(&v).unwrap();
        eitri::replace_file(b, &file, older.as_slice()).unwrap();
        guard::restart(b, &mut c.reg());
        assert_eq!(c.reg().unread(), parts);
        c.read_all();
        guard::restart(b, &mut c.reg());
        assert!(c.reg().unread().is_empty(), "once");
    })
    .unwrap();
}

// [D] (the same review) The size that the maker of an item says stands, not one that was read while it was made.
#[test]
fn the_size_that_the_maker_says_stands() {
    saman::entry(|b| {
        let i = met(b, (ItemKind::Artifact, true), |reg, id, _| {
            let size = crate::sync::register::Size {
                bytes: 7,
                shared: 0,
                sizing: Default::default(),
            };
            reg.transition(b, id, Change::Sized(size), 2).unwrap();
        });
        assert!(i.sizing.settled() && i.bytes == 7, "{i:?}");
    })
    .unwrap();
}

/// A rule of the units that cannot be read: a join by it fails after its links are made.
fn bad_rule() -> PruneDecl {
    PruneDecl {
        used: "used-units".into(),
        key: "(".into(),
        dirs: vec!["deps".into()],
    }
}

/// A job that reads a result, and what it saw at its start.
struct Reads {
    start: Start,
    sees: Vec<Option<String>>,
}

impl Case<'_> {
    /// One read of a size that is over its time: the item has none.
    fn read_too_long(&self) -> usize {
        let _clock = stund::on_this_thread(std::sync::Arc::new(NoTime(AtomicU64::new(0))));
        self.reg().measure(self.b, Duration::ZERO)
    }

    /// The build N: a file of its own and one that each build writes again, with the number of the build in each.
    fn marked(&self, n: usize) {
        let body = format!("{n:02}{}", " ".repeat(BODY as usize - 2));
        let files = [NAMES[n], "again", "used-units"].map(|f| (f, body.as_str()));
        self.built(&job(n), &tree(n), &files);
    }

    /// What the job of S sees of the files that the builds can make.
    fn all_seen(&self, s: &Start) -> Vec<Option<String>> {
        let names = NAMES.iter().copied().chain(["again"]);
        names.map(|f| self.sees(s, f)).collect()
    }

    /// The removal of the kept item PICK. HOW: whole (0), its files stay in the trash (1), or a part of them (2), or the runner
    /// dies between the record and the move (3). Whether the runner died.
    fn removed(&self, pick: usize, how: usize) -> bool {
        let (b, mut reg) = (self.b, self.reg());
        let kept = reg.kept();
        let Some(id) = kept
            .get(pick % kept.len().max(1))
            .map(|e| e.item.id.clone())
        else {
            return false;
        };
        if how == 0 {
            if let Err(e) = guard::remove_one(b, &mut reg, &id, &evict(&id), &|_| Ok(())) {
                assert!(guard::claim_live(b, &reg, &id), "{id}: {e}");
            }
            return false;
        }
        if let_go(b, &mut reg, &id).is_err() {
            return false;
        }
        if how < 3 {
            let trash = guard::trash(b, &mut reg, &id, &evict(&id)).unwrap();
            if how == 2 {
                eitri::remove_tree_slice(b, self.root.path(), Path::new(&trash), 1).unwrap();
            }
            return false;
        }
        let trash = reg.next_trash(b).unwrap();
        for e in [Event::Plan(evict(&id)), Event::Renamed(trash)] {
            reg.transition(b, &id, Change::State(e), epoch_s()).unwrap();
        }
        true
    }

    /// The removal of the kept item PICK, and a read of the sizes that begins inside it: the read walks the path of the item while
    /// its files are at neither place. ENDS: the read ends before the files are in the trash. The item then has no size but one
    /// that was on record before.
    fn removed_while_read(&self, pick: usize, ends: bool) {
        let (b, mut reg) = (self.b, self.reg());
        let kept = reg.kept();
        let Some(e) = kept.get(pick % kept.len().max(1)) else {
            return;
        };
        let id = e.item.id.clone();
        if let_go(b, &mut reg, &id).is_err() {
            return;
        }
        let (was, rel) = self.reg().get(&id).unwrap();
        let (at, away) = (self.root.path().join(rel), self.root.path().join("away"));
        let mut read = vec![];
        guard::trash_between(b, &mut reg, &id, &evict(&id), &mut || {
            eitri::rename_dir(b, &at, &away).unwrap();
            read = self.reg().read_sizes(b, LONG);
            eitri::rename_dir(b, &away, &at).unwrap();
            if ends {
                let read = std::mem::take(&mut read);
                self.reg().keep_sizes(b, read).unwrap();
            }
        })
        .unwrap();
        self.reg().keep_sizes(b, read).unwrap();
        let now = self.reg().get(&id).unwrap().0;
        let stays = was.sizing.settled() && now.bytes == was.bytes;
        assert!(!now.sizing.settled() || stays, "{was:?}: {now:?}");
        guard::empty(b, &mut self.reg(), &id).unwrap();
    }

    /// The runner died and starts again, while the process of each of JOBS lives and holds the locks of its parts.
    fn restarted(&self, jobs: Vec<Reads>) -> Vec<Reads> {
        let alive: Vec<_> = jobs
            .into_iter()
            .map(|r| {
                let paths = r.start.lock_paths();
                let locks = paths.iter().map(|p| shared_lock(self.b, p).unwrap());
                let process: Vec<LockFile> = locks.collect();
                (process, serde_json::to_string(&r.start).unwrap(), r.sees)
            })
            .collect();
        guard::restart(self.b, &mut self.reg());
        self.sweep();
        let again = |(process, record, sees): (Vec<LockFile>, String, _)| {
            let start: Start = serde_json::from_str(&record).unwrap();
            let start = start.again(self.b, self.root.path()).unwrap();
            drop(process);
            Reads { start, sees }
        };
        alive.into_iter().map(again).collect()
    }

    /// The items whose last read could not end.
    fn unreadable(&self) -> Vec<String> {
        let items = self.reg().items().into_iter();
        items
            .filter(|i| matches!(i.sizing, forseti::disk::Sizing::Unreadable { .. }))
            .map(|i| i.id)
            .collect()
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    // [P] (the same review, and the third one) Builds, builds that write while others go on, joins, joins that fail, removals of
    // any part, reads that cannot end, reads of sizes, and a runner that starts again while its builds live, or after
    // they ended with no record of it. OVER: a read that began before the step ends after it, so each event is met by a read on
    // its way; steps 10 and 11 keep one over several steps, and in step 20 a read begins inside a removal. At no point does the
    // plan go by a total under what the disk holds, whatever `serve` opens the register (each step opens it again, as a restart
    // does). With every size read, each file counts once.
    #[test]
    fn no_step_makes_the_total_that_the_plan_uses_too_low(
        steps in prop::collection::vec((0u8..21, any::<u8>(), any::<bool>()), 1..28),
    ) {
        saman::entry(|b| {
            let mut c = Case::with_depth(b, stacking(64), 3);
            let (mut n, mut early) = (0, None);
            let mut open: Vec<(usize, Start)> = vec![];
            let body = "x".repeat(BODY as usize);
            for (step, pick, over) in steps {
                let pick = usize::from(pick);
                let on_its_way = over.then(|| c.reg().read_sizes(b, LONG));
                match step {
                    0..=4 if n < NAMES.len() => {
                        // the rule of the units of this one cannot be read, so its join fails
                        c.prune = (step == 0).then(bad_rule);
                        c.line(n, pick % 3);
                        n += 1;
                    }
                    5..=7 => {
                        c.synced();
                        c.join(3, &BTreeSet::new());
                    }
                    8 => {
                        c.removed(pick, 0);
                    }
                    9 => {
                        c.sweep();
                    }
                    10 => early = Some(c.reg().read_sizes(b, Duration::ZERO)),
                    11 => {
                        if let Some(read) = early.take() {
                            c.reg().keep_sizes(b, read).unwrap();
                        }
                    }
                    12 | 13 if n < NAMES.len() => {
                        c.prune = None;
                        let s = c.start(&job(n), &tree(n), &Want::Build).unwrap();
                        c.write(&s, NAMES[n], &body);
                        open.push((n, s));
                        n += 1;
                    }
                    14..=16 if !open.is_empty() => {
                        let (of, s) = open.swap_remove(pick / 3 % open.len());
                        c.write(&s, "again", &body);
                        let how = [Ending::Passed, Ending::Red, Ending::Cut][pick % 3];
                        c.end(s, how, &tree(of));
                    }
                    17 => {
                        c.read_too_long();
                    }
                    18 => {
                        for (_, s) in &open {
                            c.write(s, "again", &body);
                        }
                        if pick % 2 == 0 {
                            // the builds ended while the runner was down: nothing recorded it
                            open.clear();
                        }
                        guard::restart(b, &mut c.reg());
                    }
                    20 => c.removed_while_read(pick / 2, pick % 2 == 0),
                    _ => {
                        c.reg().measure(b, Duration::ZERO);
                    }
                }
                if let Some(read) = on_its_way {
                    c.reg().keep_sizes(b, read).unwrap();
                }
                // the size of a part that a build still writes is that of its last read, and one that could not be read is
                // what its walk could count
                let mut not: Vec<PathBuf> = open.iter().map(|(_, s)| s.files()).collect();
                let blind = c.unreadable().into_iter();
                not.extend(blind.filter_map(|id| Some(c.dir(&part_of(&id)?).join(FILES))));
                c.not_too_low_but(&not, &format!("step {step}"));
            }
            for (of, s) in open {
                c.end(s, Ending::Passed, &tree(of));
            }
            c.sweep();
            for id in c.unreadable() {
                c.reg().transition(b, &id, Change::Measuring, epoch_s()).unwrap();
            }
            c.read_all();
            c.not_too_low("the end");
            assert!(c.reg().unread().is_empty(), "{:?}", c.reg().unread());
            let parts = c.root.path().join(PARTS);
            let mut seen = eitri::FilesSeen::default();
            let disk = eitri::tree_blocks_once(b, &parts, &|| false, &mut seen).unwrap().bytes;
            let total = ours(&c.reg().items());
            assert!(total <= disk + BODY / 2, "{total} of {disk}: {:?}", c.reg().items());
        })
        .unwrap();
    }

    // [P] (the second review of the flat folder, 2026-12-28) The real locks: builds, joins, joins that fail, jobs that read a
    // result, removals of any part, and a runner that dies inside a removal and starts again while its jobs live. The files
    // that a job sees stay the same until it ends, and no total is too low.
    #[test]
    fn no_removal_and_no_crash_takes_a_file_from_a_job_that_reads_it(
        steps in prop::collection::vec((0u8..16, any::<u8>()), 1..28),
    ) {
        saman::entry(|b| {
            let mut c = Case::with_depth(b, stacking(64), 3);
            let (mut n, mut jobs) = (0, Vec::<Reads>::new());
            for (at, (step, pick)) in steps.into_iter().enumerate() {
                let pick = usize::from(pick);
                match step {
                    0..=4 if n < NAMES.len() => {
                        c.prune = (step == 0).then(bad_rule);
                        c.marked(n);
                        n += 1;
                    }
                    5 | 6 => {
                        c.synced();
                        c.join(3, &BTreeSet::new());
                    }
                    7 | 8 if n > 0 => {
                        // a removal may have taken the result
                        let of = pick % n;
                        if let Ok(start) = c.over(&format!("t{at}"), &job(of), &tree(of)) {
                            let sees = c.all_seen(&start);
                            jobs.push(Reads { start, sees });
                        }
                    }
                    9 if !jobs.is_empty() => {
                        let r = jobs.swap_remove(pick % jobs.len());
                        assert!(!c.end(r.start, Ending::Passed, &tree(0)));
                    }
                    10..=12 => {
                        if c.removed(pick / 4, pick % 4) {
                            jobs = c.restarted(jobs);
                        }
                    }
                    13 => {
                        c.sweep();
                    }
                    14 => jobs = c.restarted(jobs),
                    _ => {
                        c.reg().measure(b, Duration::ZERO);
                    }
                }
                for r in &jobs {
                    let same = c.all_seen(&r.start) == r.sees;
                    assert!(same, "step {step}: {} lost a file", r.start.own.0);
                }
                c.not_too_low(&format!("step {step}"));
            }
            jobs.clear();
            c.restarted(jobs);
            c.read_all();
            assert!(c.reg().unread().is_empty(), "{:?}", c.reg().unread());
            c.not_too_low("the end");
        })
        .unwrap();
    }
}
