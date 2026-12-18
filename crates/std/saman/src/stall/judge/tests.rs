//! The judge's cases, each a value in and a verdict out.
//! test-pattern: pure (D)

use super::*;
use crate::stall::{Mapping, Syscall, parse_maps};

const MS: fn(u64) -> Duration = Duration::from_millis;

fn worker(on_cpu: u64, run_wait: u64) -> Worker {
    Worker {
        thread: "saman-worker-7".into(),
        tid: 7,
        state: "R (running)".into(),
        wchan: "0".into(),
        on_cpu: MS(on_cpu),
        run_wait: MS(run_wait),
        call: None,
        pc: None,
        pc_present: None,
    }
}

fn read(workers: Vec<Worker>, throttled: Option<u64>, pressure: Option<(f64, f64)>) -> Evidence {
    Evidence::Read {
        workers,
        throttled: throttled.map(MS),
        pressure: pressure.map(|(cpu, io)| Pressure {
            cpu,
            io,
            io_stalled: Duration::ZERO,
            from: PressureFrom::Cgroup,
        }),
    }
}

fn judged(late: u64, held: &[HeldPoll], evidence: Evidence) -> Verdict {
    judged_in(late, held, evidence, None)
}

/// [`judged`] with the process's MAPS.
fn judged_in(
    late: u64,
    held: &[HeldPoll],
    evidence: Evidence,
    maps: Option<&[Mapping]>,
) -> Verdict {
    judge(&Look {
        late: MS(late),
        threshold: MS(250),
        held,
        evidence,
        maps,
    })
}

fn poll(task: &str, ms: u128, wait: Option<(&str, &str)>) -> HeldPoll {
    HeldPoll {
        thread: "saman-worker-7".into(),
        task: task.into(),
        ms,
        wait: wait.map(|(s, w)| (s.to_owned(), w.to_owned())),
        call: None,
        pc: None,
        pc_present: None,
    }
}

/// A hub's mappings as `/proc/self/maps` shows them: its binary (code at `0x5615_0000_0000`), a library, the heap, and
/// EXTRA lines.
fn maps_with(extra: &str) -> Vec<Mapping> {
    parse_maps(&format!(
        "561500000000-561501000000 r-xp 00000000 00:2a 11 /opt/hub/ratatoskr\n\
         561501000000-561502000000 rw-p 01000000 00:2a 11 /opt/hub/ratatoskr\n\
         7f8db0000000-7f8db0200000 r-xp 00000000 00:2a 12 /usr/lib64/libc.so.6\n\
         7f8db0200000-7f8db0300000 r--p 00200000 00:2a 12 /usr/lib64/libc.so.6\n\
         7f8dc0000000-7f8dc0400000 rw-p 00000000 00:00 0 [heap]\n\
         {extra}"
    ))
}

/// A pc in the hub's binary's code.
const PC_IN_BINARY: u64 = 0x5615_0033_8350;

/// `openat` on the machine's architecture.
#[cfg(target_arch = "x86_64")]
const OPENAT: i64 = 257;
#[cfg(target_arch = "aarch64")]
const OPENAT: i64 = 56;

/// A poll of TASK whose worker sleeps in the disk's wait (`folio_wait_bit_common`) in CALL.
fn sleeping_in(task: &str, call: Syscall) -> HeldPoll {
    HeldPoll {
        call: Some(call),
        ..poll(task, 319, Some(("D (disk sleep)", "folio_wait_bit_common")))
    }
}

/// A poll of `debug:bisect` asleep in no call with its pc at PC.
fn page_wait_at(pc: u64) -> HeldPoll {
    HeldPoll {
        pc: Some(pc),
        ..sleeping_in("debug:bisect", Syscall::Outside)
    }
}

/// The stall of the conformance row `debug/bisect-runs-sealed`: a worker in `debug:bisect` sleeps in the disk's wait for
/// 319 ms, in no system call, its pc in the hub's binary, the process maps no data file, and the disk's pressure is 0.8
/// (under its bound). A page of the binary is read: no call of the hub's made it, so it is the machine's.
#[test]
fn a_worker_asleep_for_a_page_of_the_binary_in_no_call_is_the_disks_whatever_its_pressure() {
    let (p, maps) = ([page_wait_at(PC_IN_BINARY)], maps_with(""));
    let ev = || read(vec![worker(0, 0)], Some(0), Some((0.0, 0.8)));
    let v = judged_in(55, &p, ev(), Some(&maps));
    let Verdict::Late(line) = v else {
        panic!("{v:?}")
    };
    assert!(line.contains("a page of the hub's own binary"), "{line}");
    assert!(line.contains("in no call"), "{line}");
}

/// The other side: a data file that the hub maps (a store's, an index's) is read by a fault of the hub's own code, so the
/// sleep is a hold, and it names the files. So is a pc in no code of the binary or a library, and so is a process whose
/// mappings cannot be read.
#[test]
fn a_page_wait_is_held_when_the_hub_maps_a_data_file_or_its_pc_is_in_no_image_or_its_maps_are_unknown()
 {
    let ev = || read(vec![worker(0, 0)], Some(0), Some((0.0, 0.8)));
    // the pc is in the binary, but the process maps a store
    let data = maps_with(
        "7f8dd0000000-7f8dd0800000 rw-s 00000000 00:2a 99 /data/hub/runtime.db\n\
         7f8dd0800000-7f8dd0900000 r--s 00000000 00:2a 98 /data/hub/index.mdb\n",
    );
    let v = judged_in(55, &[page_wait_at(PC_IN_BINARY)], ev(), Some(&data));
    let Verdict::Held(lines) = v else {
        panic!("{v:?}")
    };
    let last = lines.last().unwrap();
    assert!(
        last.contains("/data/hub/runtime.db") && last.contains("/data/hub/index.mdb"),
        "{lines:?}"
    );
    // the pc is in the mapped store itself (code read from a data file), and in the heap
    for pc in [0x7f8d_d000_1000, 0x7f8d_c000_1000] {
        let maps =
            maps_with("7f8dd0000000-7f8dd0800000 rw-s 00000000 00:2a 99 /data/hub/runtime.db\n");
        let v = judged_in(55, &[page_wait_at(pc)], ev(), Some(&maps));
        assert!(matches!(v, Verdict::Held(_)), "pc {pc:#x}: {v:?}");
    }
    let clean = maps_with("");
    let v = judged_in(55, &[page_wait_at(0x7f8d_c000_1000)], ev(), Some(&clean));
    let Verdict::Held(lines) = v else {
        panic!("{v:?}")
    };
    assert!(
        lines.last().unwrap().contains("no code of the binary"),
        "{lines:?}"
    );
    // no pc, or maps that cannot be read: not proven, so a hold
    let nopc = HeldPoll {
        pc: None,
        ..page_wait_at(0)
    };
    assert!(matches!(
        judged_in(55, &[nopc], ev(), Some(&clean)),
        Verdict::Held(_)
    ));
    let v = judged_in(55, &[page_wait_at(PC_IN_BINARY)], ev(), None);
    assert!(matches!(v, Verdict::Held(_)), "{v:?}");
}

/// A page wait with the pc's own page absent is a wait for the code itself (a page of the binary that no thread ran
/// before, read from a loaded disk), whatever else the hub maps: a hub always maps its stores, so the files it maps
/// cannot tell this wait from a fault in a store (the stall of `server::every_snapshot_the_hub_builds_passes_the_registry_check`:
/// a worker in `conn` for 341 ms, in no call, the disk's pressure 23).
#[test]
fn a_page_wait_for_the_page_of_the_pc_itself_is_the_disks_though_the_hub_maps_a_store() {
    let ev = || read(vec![worker(0, 0)], Some(0), Some((0.0, 23.1)));
    let maps = maps_with("7f8dd0000000-7f8dd0800000 rw-s 00000000 00:2a 99 /data/hub/runtime.db\n");
    let cold = HeldPoll {
        pc_present: Some(false),
        ..page_wait_at(PC_IN_BINARY)
    };
    let v = judged_in(214, &[cold], ev(), Some(&maps));
    let Verdict::Late(line) = v else {
        panic!("{v:?}")
    };
    assert!(line.contains("page of its own code"), "{line}");
    assert!(line.contains("in no call"), "{line}");
}

/// The other side: the pc's page is mapped (the thread runs code it has run and waits for a page of DATA), or not known:
/// with a store mapped it stays a hold, naming the file. A pc in no code of the binary stays a hold, present or not.
#[test]
fn a_page_wait_of_a_thread_that_runs_is_held_when_the_hub_maps_a_store() {
    let ev = || read(vec![worker(0, 0)], Some(0), Some((0.0, 23.1)));
    let maps = maps_with("7f8dd0000000-7f8dd0800000 rw-s 00000000 00:2a 99 /data/hub/runtime.db\n");
    for present in [Some(true), None] {
        let p = HeldPoll {
            pc_present: present,
            ..page_wait_at(PC_IN_BINARY)
        };
        let v = judged_in(214, &[p], ev(), Some(&maps));
        let Verdict::Held(lines) = v else {
            panic!("{present:?}: {v:?}")
        };
        assert!(
            lines.last().unwrap().contains("/data/hub/runtime.db"),
            "{lines:?}"
        );
    }
    let heap = HeldPoll {
        pc_present: Some(false),
        ..page_wait_at(0x7f8d_c000_1000)
    };
    let v = judged_in(214, &[heap], ev(), Some(&maps));
    assert!(matches!(v, Verdict::Held(_)), "{v:?}");
}

/// The same sleep inside `openat` is the hub's own file call on a worker: held and named, with the disk loaded or not.
#[test]
fn a_worker_asleep_in_a_file_call_is_held_and_names_the_call_whatever_the_disks_pressure() {
    let p = [sleeping_in("debug:bisect", Syscall::In(OPENAT))];
    for io in [0.8, 40.0] {
        let v = judged(55, &p, read(vec![worker(0, 0)], Some(0), Some((0.0, io))));
        let Verdict::Held(lines) = v else {
            panic!("io {io}: {v:?}")
        };
        assert!(
            lines[0].contains("debug:bisect") && lines[0].contains("in the file call openat"),
            "{lines:?}"
        );
    }
}

/// A sleep in the disk's wait with no word of the call (a kernel that gives none) keeps the judge's old rule: the
/// machine's only when the disk's pressure is over its bound.
#[test]
fn a_disk_sleep_with_no_word_of_its_call_is_judged_by_the_disks_pressure() {
    let p = [HeldPoll {
        call: None,
        ..sleeping_in("debug:bisect", Syscall::Outside)
    }];
    let calm = judged(55, &p, read(vec![worker(0, 0)], Some(0), Some((0.0, 0.8))));
    assert!(matches!(calm, Verdict::Held(_)), "{calm:?}");
    let loaded = judged(55, &p, read(vec![worker(0, 0)], Some(0), Some((0.0, 12.0))));
    assert!(matches!(loaded, Verdict::Late(_)), "{loaded:?}");
}

/// A worker that no poll names, asleep in the disk's wait (`read_extent_buffer_pages`) in CALL with its pc at PC, whose
/// page is PRESENT or not.
fn worker_asleep(call: Option<Syscall>, pc: Option<u64>, pc_present: Option<bool>) -> Worker {
    Worker {
        state: "D (disk sleep)".into(),
        wchan: "read_extent_buffer_pages".into(),
        call,
        pc,
        pc_present,
        ..worker(6, 0)
    }
}

/// The evidence of the gate `c26b` (`agents/update-waits-only-for-a-running-turn`): the disk's mean pressure 3.2, the CPU's
/// 0.1, and STALLED the time that some task of the cgroup waited for the disk over the lateness.
fn calm_disk(workers: Vec<Worker>, stalled: u64) -> Evidence {
    Evidence::Read {
        workers,
        throttled: Some(MS(0)),
        pressure: Some(Pressure {
            cpu: 0.1,
            io: 3.2,
            io_stalled: MS(stalled),
            from: PressureFrom::Cgroup,
        }),
    }
}

/// The same wait is judged the same on both paths: as a poll that is held (a named task) and as a worker that no poll
/// names (the evidence's workers). The case of `c26b`: late 334 ms, the wait in the file system, the mean pressure low.
/// The old judge said the machine's for the poll in no call, and the hub's for the worker with no look at its call.
#[test]
fn the_same_disk_wait_is_judged_alike_as_a_held_poll_and_as_a_worker() {
    let code = maps_with("");
    let store = maps_with("7f8dd0000000-7f8dd0100000 r--s 00000000 00:2a 99 /state/index.db\n");
    // (what the kernel says of the thread, the maps, the verdict both paths must give)
    let cases: [(Syscall, Option<bool>, &[Mapping], bool); 4] = [
        // a page of its own code that is not mapped yet: the machine's
        (Syscall::Outside, Some(false), &code, false),
        // in the binary, and the hub maps no data file: the machine's
        (Syscall::Outside, Some(true), &code, false),
        // a data file that the hub maps is read by its own code: the hub's
        (Syscall::Outside, Some(true), &store, true),
        // a file call made on a worker: the hub's, whatever the load
        (Syscall::In(OPENAT), None, &code, true),
    ];
    for (call, present, maps, hub_made_it) in cases {
        let pc = (call == Syscall::Outside).then_some(PC_IN_BINARY);
        let poll = HeldPoll {
            pc,
            pc_present: present,
            ..sleeping_in("past:follow", call)
        };
        let as_poll = judged_in(334, &[poll], calm_disk(vec![worker(0, 0)], 0), Some(maps));
        let w = worker_asleep(Some(call), pc, present);
        let as_worker = judged_in(334, &[], calm_disk(vec![w], 0), Some(maps));
        assert_eq!(
            as_poll.is_held(),
            hub_made_it,
            "{call:?} present {present:?}: the poll: {as_poll:?}"
        );
        assert_eq!(
            as_worker.is_held(),
            hub_made_it,
            "{call:?} present {present:?}: the worker: {as_worker:?}"
        );
        if hub_made_it && call != Syscall::Outside {
            let Verdict::Held(lines) = as_worker else {
                unreachable!()
            };
            assert!(lines.join(";").contains("openat"), "{lines:?}");
        }
    }
}

/// With no word of the call, one short stall of the disk is shown by the counter, not by the ten-second mean: the disk
/// stalled the cgroup for half of the lateness or more is the machine's, on both paths; less is the hub's.
#[test]
fn a_short_stall_of_the_disk_shows_in_the_counter_when_the_mean_cannot() {
    for (stalled, machines) in [(200, true), (60, false)] {
        let w = worker_asleep(None, None, None);
        let as_worker = judged(334, &[], calm_disk(vec![w], stalled));
        let poll = HeldPoll {
            call: None,
            ..sleeping_in("past:follow", Syscall::Outside)
        };
        let as_poll = judged(334, &[poll], calm_disk(vec![worker(0, 0)], stalled));
        for (path, v) in [("worker", as_worker), ("poll", as_poll)] {
            assert_eq!(
                matches!(v, Verdict::Late(_)),
                machines,
                "stalled {stalled} ms, the {path}: {v:?}"
            );
        }
    }
}

/// The case of the gate `ui-w6-g4`: late 1505 ms, the workers ran and did not wait, the machine shows no load: the hub's
/// own code held the worker, though no task is named.
#[test]
fn a_late_runtime_whose_worker_ran_with_no_load_is_held_unnamed() {
    let v = judged(
        1505,
        &[],
        read(vec![worker(1300, 40)], Some(0), Some((1.0, 0.5))),
    );
    let Verdict::Held(lines) = v else {
        panic!("{v:?}")
    };
    assert!(lines[0].contains("ran 1300 ms on the CPU"), "{lines:?}");
}

/// The same lateness with the run-queue wait of most of it: the machine did not run the thread.
#[test]
fn a_worker_that_waited_to_run_for_half_the_lateness_is_the_machines() {
    let v = judged(
        1505,
        &[],
        read(vec![worker(100, 1300)], Some(0), Some((1.0, 0.5))),
    );
    let Verdict::Late(line) = v else {
        panic!("{v:?}")
    };
    assert!(line.contains("waited 1300 ms to run"), "{line}");
    // and a throttle, or a pressure over its bound, is the machine's although the thread's wait is small
    for ev in [
        read(vec![worker(1300, 40)], Some(300), Some((1.0, 0.5))),
        read(vec![worker(1300, 40)], Some(0), Some((25.0, 0.5))),
        read(vec![worker(1300, 40)], Some(0), Some((1.0, 12.0))),
    ] {
        assert!(matches!(judged(1505, &[], ev), Verdict::Late(_)));
    }
}

/// A poll in progress past the threshold is the hub's code, named.
#[test]
fn a_poll_held_past_the_threshold_is_held_with_its_task() {
    let v = judged(
        60,
        &[poll(
            "session:turn",
            400,
            Some(("S (sleeping)", "futex_wait_queue")),
        )],
        read(vec![worker(10, 10)], Some(0), Some((1.0, 0.5))),
    );
    let Verdict::Held(lines) = v else {
        panic!("{v:?}")
    };
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0].starts_with("saman-worker-7 in session:turn for 400 ms"),
        "{lines:?}"
    );
}

/// A poll the machine did not run (the worker waited on a run queue for half of it) is the machine's lateness; the same
/// poll with the worker on the CPU is the hub's code.
#[test]
fn a_poll_whose_worker_waited_to_run_is_the_machines_and_one_that_ran_is_held() {
    let p = [poll("search:tier2", 14_876, Some(("R (running)", "0")))];
    let waited = read(vec![worker(100, 14_000)], Some(0), Some((1.0, 0.5)));
    assert!(matches!(judged(14_878, &p, waited), Verdict::Late(_)));
    let ran = read(vec![worker(14_000, 100)], Some(0), Some((1.0, 0.5)));
    assert!(matches!(judged(14_878, &p, ran), Verdict::Held(_)));
}

/// A task that waits on a lock whose owner is not known is still a hold, with the owner `unknown`.
#[test]
fn a_lock_wait_with_an_unknown_owner_is_held() {
    let v = judged(
        60,
        &[poll("lock wait (owner unknown)", 400, None)],
        Evidence::Unavailable,
    );
    assert!(
        matches!(&v, Verdict::Held(l) if l[0].contains("owner unknown")),
        "{v:?}"
    );
}

/// A held worker in a wait inside a file system, with the disk's pressure over its bound, is the disk's load; with the
/// disk quiet it is the hub's call.
#[test]
fn a_held_worker_in_a_disk_wait_is_the_disks_only_while_the_disk_is_loaded() {
    let p = [poll(
        "proc:record",
        282,
        Some(("D (disk sleep)", "folio_wait_bit_common")),
    )];
    assert!(matches!(
        judged(300, &p, read(vec![], Some(0), Some((1.0, 30.0)))),
        Verdict::Late(_)
    ));
    assert!(matches!(
        judged(300, &p, read(vec![], Some(0), Some((1.0, 1.0)))),
        Verdict::Held(_)
    ));
    // no evidence is no proof of a load: the hold stands
    assert!(matches!(
        judged(300, &p, Evidence::Unavailable),
        Verdict::Held(_)
    ));
}

/// The stall of the gate cand17 (`agents_hook::the_hook_command_guards_a_repositorys_worktree`): two workers in `conn`,
/// one asleep in the disk's wait (`folio_wait_bit_common`, in no known call) and one in a futex wait (the lock that the
/// first holds), the disk's pressure 23.9. The futex waiter waits for a lock whose holder waits for the disk: the machine's.
#[test]
fn a_futex_waiter_beside_a_worker_in_the_disks_wait_is_the_disks_while_the_disk_is_loaded() {
    let p = [
        poll(
            "conn",
            561,
            Some(("D (disk sleep)", "folio_wait_bit_common")),
        ),
        poll("conn", 373, Some(("S (sleeping)", "futex_do_wait"))),
    ];
    let loaded = read(vec![], Some(0), Some((18.9, 23.9)));
    let v = judged(628, &p, loaded);
    assert!(
        matches!(&v, Verdict::Late(l) if l.contains("held by the disk")),
        "{v:?}"
    );
}

/// A futex wait with no worker in the disk's wait beside it, or beside a worker that runs, or with the disk quiet, is a
/// lock the hub's own code holds: a stall.
#[test]
fn a_futex_wait_stays_a_hold_unless_a_held_worker_waits_for_the_loaded_disk() {
    let d = poll(
        "conn",
        561,
        Some(("D (disk sleep)", "folio_wait_bit_common")),
    );
    let futex = poll("conn", 373, Some(("S (sleeping)", "futex_do_wait")));
    let runs = poll("conn", 400, Some(("R (running)", "0")));
    let loaded = || read(vec![], Some(0), Some((1.0, 23.9)));
    // two futex waits: the lock's holder is no held worker that waits for the disk
    assert!(matches!(
        judged(628, &[futex.clone(), futex.clone()], loaded()),
        Verdict::Held(_)
    ));
    // a worker that runs holds the lock
    assert!(matches!(
        judged(628, &[d.clone(), runs], loaded()),
        Verdict::Held(_)
    ));
    // the disk is quiet: the sleep is the hub's call
    assert!(matches!(
        judged(628, &[d, futex], read(vec![], Some(0), Some((1.0, 1.0)))),
        Verdict::Held(_)
    ));
}

/// Late with nothing held, no machine cause and no worker on the CPU: nothing explains it.
#[test]
fn a_lateness_nothing_explains_is_unexplained_and_fails_a_test() {
    let idle = Worker {
        state: "S (sleeping)".into(),
        wchan: "ep_poll".into(),
        ..worker(5, 5)
    };
    let v = judged(
        5100,
        &[],
        read(vec![idle.clone()], Some(0), Some((1.0, 0.5))),
    );
    assert!(matches!(&v, Verdict::Unexplained(_)), "{v:?}");
    assert!(v.fails_a_test());
    // late 30 s with the CPU's pressure high: the machine's, a warning
    let v = judged(30_000, &[], read(vec![idle], Some(0), Some((60.0, 0.5))));
    assert!(matches!(&v, Verdict::Late(_)), "{v:?}");
    assert!(!v.fails_a_test());
}

/// Evidence that cannot be read is not proven: a warning, never a fail.
#[test]
fn evidence_that_cannot_be_read_is_a_warning() {
    let v = judged(5100, &[], Evidence::Unavailable);
    assert!(
        matches!(&v, Verdict::Late(l) if l.contains("not proven")),
        "{v:?}"
    );
    assert!(!v.fails_a_test());
    assert_eq!(judged(100, &[], Evidence::Unavailable), Verdict::Quiet);
}

/// One failing look is a thread that was not scheduled; two in a row are a stall, told once, and its end is told once.
/// A machine's lateness before the hold in the same episode does not tell the stall away.
#[test]
fn a_stall_is_two_failing_looks_after_a_late_one_in_one_episode() {
    let mut e = Episode::default();
    let held = Verdict::Held(vec!["w in t for 400 ms".into()]);
    let late = Verdict::Late("the machine".into());
    assert_eq!(e.step(&Verdict::Quiet), Event::Nothing);
    assert_eq!(e.step(&late), Event::Late("the machine".into()));
    // told once
    assert_eq!(e.step(&late), Event::Nothing);
    assert_eq!(e.step(&held), Event::Nothing);
    assert_eq!(
        e.step(&held),
        Event::Stall {
            unexplained: false,
            line: "w in t for 400 ms".into()
        }
    );
    assert_eq!(e.step(&held), Event::Nothing);
    assert_eq!(e.step(&Verdict::Quiet), Event::Ended);
    // a late look between two failing ones breaks the run
    assert_eq!(e.step(&held), Event::Nothing);
    assert!(matches!(e.step(&late), Event::Late(_)));
    assert_eq!(e.step(&held), Event::Nothing);
    // unexplained is a stall that says so
    let mut e = Episode::default();
    let un = Verdict::Unexplained("nothing".into());
    assert_eq!(e.step(&un), Event::Nothing);
    assert!(matches!(
        e.step(&un),
        Event::Stall {
            unexplained: true,
            ..
        }
    ));
}

/// The control plane's reading: a lateness that is the machine's or unexplained reads slow, for under the unit's own
/// watchdog; a hold of the hub's code and a lateness past the watchdog never do.
#[test]
fn a_lateness_that_is_not_the_hubs_reads_slow_until_the_unit_watchdog() {
    let late = Verdict::Late("the machine".into());
    let un = Verdict::Unexplained("nothing".into());
    let held = Verdict::Held(vec!["w in t".into()]);
    assert!(reads_slow(&late, MS(30_000)));
    assert!(reads_slow(&un, MS(30_000)));
    assert!(!reads_slow(&held, MS(300)));
    assert!(!reads_slow(&Verdict::Quiet, MS(300)));
    // at the unit's watchdog the beat reads as it stands: the ping stops
    assert!(!reads_slow(&late, WATCHDOG_SEC));
    assert!(!reads_slow(&un, WATCHDOG_SEC + MS(1)));
    assert!(reads_slow(&un, WATCHDOG_SEC - MS(1)));
}

/// macOS (test j): the host's busy share from two reads of its tick counters, and the process evidence by value.
#[test]
fn the_macos_readings_parse_by_value() {
    assert_eq!(busy_percent([10, 10, 80, 0], [20, 20, 160, 0]), Some(20.0));
    assert_eq!(busy_percent([1, 1, 1, 1], [1, 1, 1, 1]), None);
    // an idle host: no pressure; a busy one over the CPU bound reads the machine's
    let ev = process_evidence(MS(100), busy_percent([0, 0, 0, 0], [50, 30, 20, 0]));
    assert!(matches!(
        &ev,
        Evidence::Read { pressure: Some(p), .. } if p.cpu == 80.0 && p.from == PressureFrom::Host
    ));
    assert!(matches!(judged(5100, &[], ev), Verdict::Late(_)));
    // the process ran through the lateness on a quiet host: the hub's own
    let ran = process_evidence(MS(4000), busy_percent([0, 0, 0, 0], [1, 1, 98, 0]));
    assert!(matches!(judged(5100, &[], ran), Verdict::Held(_)));
    // a quiet host and a quiet process: nothing explains it
    let quiet = process_evidence(MS(10), Some(1.0));
    assert!(matches!(judged(5100, &[], quiet), Verdict::Unexplained(_)));
}

/// Test (g): over any sequence of looks, the episode tells each stall once and its end once, and each machine cause once
/// between two quiet looks. A stall is a maximal run of two or more failing looks (`Held`, `Unexplained`); a look that is
/// not failing ends it.
#[test]
fn over_any_order_of_looks_the_episode_tells_one_line_for_each_stall() {
    let kinds = |n: u64| match n % 4 {
        0 => Verdict::Quiet,
        1 => Verdict::Late("machine".into()),
        2 => Verdict::Held(vec!["w in t".into()]),
        _ => Verdict::Unexplained("nothing".into()),
    };
    let failing = |v: &Verdict| matches!(v, Verdict::Held(_) | Verdict::Unexplained(_));
    for seed in 1..=300u64 {
        let mut rng = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut next = move || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let looks: Vec<Verdict> = (0..60).map(|_| kinds(next())).collect();
        let mut e = Episode::default();
        let (mut stalls, mut ends, mut runs) = (0u32, 0u32, 0u32);
        let (mut lates, mut open) = (0u32, false);
        let mut run = 0u32;
        for (i, v) in looks.iter().enumerate() {
            // the model of a stall: a run of failing looks reaching two
            run = if failing(v) { run + 1 } else { 0 };
            if run == 2 {
                runs += 1;
            }
            match e.step(v) {
                Event::Stall { .. } => {
                    assert!(
                        run >= 2,
                        "seed {seed} look {i}: a stall before two failing looks"
                    );
                    assert!(!open, "seed {seed} look {i}: a second stall in one episode");
                    open = true;
                    stalls += 1;
                }
                Event::Ended => {
                    assert!(open, "seed {seed} look {i}: an end with no stall");
                    assert!(!failing(v), "seed {seed} look {i}: ended by a failing look");
                    open = false;
                    ends += 1;
                }
                Event::Late(_) => {
                    lates += 1;
                    assert!(lates <= 1, "seed {seed} look {i}: a cause told twice");
                    assert!(matches!(v, Verdict::Late(_)));
                }
                Event::Nothing => {}
            }
            if matches!(v, Verdict::Quiet) {
                lates = 0;
            }
        }
        assert_eq!(
            stalls, runs,
            "seed {seed}: one line for each run of failing looks"
        );
        assert_eq!(
            stalls - ends,
            u32::from(open),
            "seed {seed}: every stall but the open one has its end"
        );
    }
}

// ---- the readers' fixtures ----

#[test]
fn schedstat_gives_the_time_on_the_cpu_and_the_wait_to_run() {
    assert_eq!(
        parse_schedstat("1500000000 300000000 42\n"),
        Some((MS(1500), MS(300)))
    );
    assert_eq!(parse_schedstat("nope"), None);
}

#[test]
fn cpu_stat_gives_the_throttled_time() {
    let text = "usage_usec 100\nuser_usec 60\nsystem_usec 40\nnr_periods 9\nnr_throttled 3\nthrottled_usec 250000\nnr_bursts 0\n";
    assert_eq!(parse_throttled(text), Some(MS(250)));
    assert_eq!(parse_throttled("usage_usec 100\n"), None);
}

#[test]
fn a_pressure_file_gives_some_avg10() {
    let text = "some avg10=23.45 avg60=10.00 avg300=1.00 total=123456\nfull avg10=1.00 avg60=0.00 avg300=0.00 total=1\n";
    assert_eq!(parse_pressure(text), Some(23.45));
    assert_eq!(parse_pressure("full avg10=1.00\n"), None);
}

#[test]
fn a_pressure_file_gives_the_time_some_task_waited_in_total() {
    let text = "some avg10=3.20 avg60=1.00 avg300=0.10 total=1234567\nfull avg10=1.00 avg60=0.00 avg300=0.00 total=9\n";
    assert_eq!(
        parse_pressure_total(text),
        Some(Duration::from_micros(1_234_567))
    );
    assert_eq!(parse_pressure_total("full total=9\n"), None);
}

#[test]
fn the_own_cgroup_folder_is_read_from_proc_self_cgroup() {
    assert_eq!(
        cgroup_dir("0::/user.slice/app.scope\n").as_deref(),
        Some("/sys/fs/cgroup/user.slice/app.scope")
    );
    // in a container with its own cgroup namespace the hub's folder is the root of the mount
    assert_eq!(cgroup_dir("0::/\n").as_deref(), Some("/sys/fs/cgroup"));
    assert_eq!(cgroup_dir("12:cpu:/x\n"), None);
}

/// The hub's cgroup first; the host's `/proc/pressure` only for a file that is missing.
#[test]
fn the_pressure_is_the_hubs_cgroup_and_the_hosts_only_where_that_is_missing() {
    let own_cpu = "some avg10=5.00 avg60=0 avg300=0 total=1\n";
    let own_io = "some avg10=6.00 avg60=0 avg300=0 total=1\n";
    let host_cpu = "some avg10=90.00 avg60=0 avg300=0 total=1\n";
    let host_io = "some avg10=80.00 avg60=0 avg300=0 total=1\n";
    // the cgroup's files answer: the host's load is not the hub's
    let p = pressure_from(Some(own_cpu), Some(own_io), Some(host_cpu), Some(host_io)).unwrap();
    assert_eq!((p.cpu, p.io, p.from), (5.0, 6.0, PressureFrom::Cgroup));
    // no cgroup files: the host's
    let p = pressure_from(None, None, Some(host_cpu), Some(host_io)).unwrap();
    assert_eq!((p.cpu, p.io, p.from), (90.0, 80.0, PressureFrom::Host));
    // nothing anywhere: no pressure
    assert_eq!(pressure_from(None, None, None, None), None);
}
