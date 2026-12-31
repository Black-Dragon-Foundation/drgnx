//! The disk guard as `serve` drives it over the fake platform (runners repair batch 4). test-pattern: [D] `serve` driven by
//! hand; no clock, no thread.

use super::*;

/// [D] A btrfs with 0 bytes unallocated and much free space inside its chunks removes nothing and holds no job, also on a
/// network disk.
#[test]
fn a_btrfs_with_nothing_unallocated_removes_nothing_and_holds_no_job() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(10 * 3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        hello(b, &mut s);
        let root = d.path().join("root");
        let idle = crate::sync::register::epoch_s() - 3 * 3600;
        put(b, d.path(), "outputs/idle3h", ItemKind::Output, idle);
        saman::lock(&calls).fs = vec![forseti::disk::FsReading {
            mount: "/".into(),
            fstype: "btrfs".into(),
            free: 500 * GB,
            total: 1000 * GB,
            adapter: true,
            network: true,
            btrfs: Some(forseti::disk::Btrfs {
                unallocated: 0,
                data_total: 900 * GB,
                data_used: 400 * GB,
                ..Default::default()
            }),
            ..Default::default()
        }];
        s.guard_pass_now();
        let kept = eitri::fs::present(b, root.join("outputs/idle3h"));
        out.take();
        s.handle(
            b,
            Frame::Job {
                r: jr(),
                spec: Box::new(crate::serve::tests_spec()),
                priority: forseti::Priority::P3,
                expected: None,
                input_key: String::new(),
                est: Default::default(),
            },
        );
        let frames = out.take();
        let admitted = frames.iter().any(|f| matches!(f, Frame::Admit { .. }));
        assert_eq!(
            (kept, admitted),
            (true, true),
            "(kept, admitted): {frames:?}"
        );
    })
    .unwrap();
}

/// [D] (2026-12-31) The cleaning goes before new jobs: an offer that comes while the disk is made free waits in the
/// runner, with no answer, and the end of the pass admits it.
#[test]
fn an_offer_waits_while_the_disk_is_made_free() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, ..) = serve(b, d.path());
        hello(b, &mut s);
        s.disk.cleaning = true;
        out.take();
        s.handle(
            b,
            Frame::Job {
                r: jr(),
                spec: Box::new(crate::serve::tests_spec()),
                priority: forseti::Priority::P3,
                expected: None,
                input_key: String::new(),
                est: Default::default(),
            },
        );
        let answered = |f: &Frame| matches!(f, Frame::Admit { .. } | Frame::Refuse { .. });
        let frames = out.take();
        assert!(!frames.iter().any(answered), "{frames:?}");
        assert_eq!(s.offers_wait.len(), 1);
        s.guard_pass_now();
        let frames = out.take();
        assert!(
            frames.iter().any(|f| matches!(f, Frame::Admit { .. })),
            "{frames:?}"
        );
        assert!(!s.disk.cleaning);
    })
    .unwrap();
}

/// [D] An idle runner whose disk was read-only looks at it again by itself: no job runs there whose end would report the
/// disk, so the refused job has the free-space check armed, and its report of the writable disk ends the hub's hold.
#[test]
fn a_disk_that_is_writable_again_is_reported_by_an_idle_runner() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(48 * 3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        hello(b, &mut s);
        let fs = |read_only: bool| forseti::disk::FsReading {
            mount: "/".into(),
            fstype: "ext4".into(),
            free: 500 * GB,
            total: 1000 * GB,
            read_only,
            ..Default::default()
        };
        saman::lock(&calls).fs = vec![fs(true)];
        offer(b, &mut s);
        out.take();
        saman::lock(&calls).fs = vec![fs(false)];
        s.disk.last_pass = s.disk.last_pass - Duration::from_secs(24 * 3600);
        assert!(s.tick(b) == Next::Go);
        let frames = out.take();
        assert!(
            frames
                .iter()
                .any(|f| matches!(f, Frame::Disk(r) if r.fs.iter().all(|f| !f.read_only))),
            "the check reports the writable disk: {frames:?}"
        );
    })
    .unwrap();
}

/// [D] An eviction's frame carries what the filesystem gave back: the `df` delta around the removal.
#[test]
fn a_guard_pass_reports_what_the_filesystem_gave_back() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        put(b, d.path(), "artifacts/old", ItemKind::Artifact, 0);
        // the pass's own read, then around the removal: 10 GB free before, 14 GB after
        saman::lock(&calls).disk_free = [10 * GB, 10 * GB, 14 * GB].into();
        s.guard_pass_now();
        let frames = out.take();
        let freed = frames.iter().find_map(|f| match f {
            Frame::Evicted { done, .. } => done
                .iter()
                .find(|e| e.id == "artifacts/old")
                .map(|e| e.freed),
            _ => None,
        });
        assert_eq!(freed, Some(Some(4 * GB)), "{frames:?}");
    })
    .unwrap();
}

/// [D] (batch 4, the idle-minute rule) The free-space check has a timer only while a job or an offer waits for disk: an
/// idle runner, even with its last pass a day old, wakes nothing and sends no `disk` frame; with a refused offer waiting
/// for disk the same age starts the check, which reports the whole disk.
#[test]
fn the_free_space_check_has_a_timer_only_while_something_waits_for_disk() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(48 * 3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        // a day since the last pass, and nothing waits: no timer
        s.disk.last_pass = s.disk.last_pass - Duration::from_secs(24 * 3600);
        assert!(!s.disk_check_due());
        assert!(s.tick(b) == Next::Go);
        let frames = out.take();
        assert!(
            !frames.iter().any(|f| matches!(f, Frame::Disk(_))),
            "an idle runner reports no disk at a tick: {frames:?}"
        );
        // an offer refused for disk waits: the check is due, and its report is the whole disk
        s.link.refused("w1", true, false);
        assert!(s.disk_check_due());
        assert!(s.tick(b) == Next::Go);
        let frames = out.take();
        assert!(
            frames.iter().any(|f| matches!(f, Frame::Disk(_))),
            "the check reports: {frames:?}"
        );
        // the job is admitted elsewhere or its need is covered: the wait ends, and so does the timer
        s.link.released("w1");
        assert!(!s.disk_check_due());
    })
    .unwrap();
}

/// [D] (the fleet's disk drill, 2026-12-25) A job that the hub holds for this disk is not offered, so the hub says it: the
/// disk is checked for it as for a refused offer, soon and not after the interval of a quiet disk, and the hub hears the room
/// of that read at once.
#[test]
fn a_job_that_the_hub_holds_for_the_disk_has_the_free_space_check() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(48 * 3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        hello(b, &mut s);
        saman::lock(&calls).disk_free = [10 * GB].into();
        s.disk.next_check = Some(Duration::from_secs(1800));
        let held = |disk_mib| Frame::JobWaiting {
            yes: true,
            disk_mib,
        };
        s.handle(b, held(Some(40 << 10)));
        assert!(!s.disk_check_due(), "it looked now");
        out.take();
        s.disk.last_pass = s.disk.last_pass - Duration::from_secs(61);
        assert!(s.disk_check_due());
        // something outside drgnx went away
        saman::lock(&calls).disk_free = [90 * GB].into();
        assert!(s.tick(b) == Next::Go);
        let frames = out.take();
        let mut rooms = frames.iter().rev().filter_map(|f| match f {
            Frame::State { disk, .. } => disk.map(|d| d.free_mib),
            _ => None,
        });
        assert_eq!(rooms.next(), Some((90 * GB) >> 20), "{frames:?}");
        s.handle(b, held(None));
        s.disk.last_pass = s.disk.last_pass - Duration::from_secs(24 * 3600);
        assert!(!s.disk_check_due(), "nothing waits");
    })
    .unwrap();
}

/// [D] A pass makes the room that a job held for the disk needs, over what the policy cleans to; a need that no removal
/// can meet costs nothing.
#[test]
fn a_pass_makes_the_room_of_a_held_job_or_removes_nothing_for_it() {
    saman::entry(|b| {
        for (free_gb, goes) in [(95, false), (299, true)] {
            let d = tempfile::tempdir().unwrap();
            let (mut s, _out, calls, _) = serve(b, d.path());
            hello(b, &mut s);
            for n in ["artifacts/a", "artifacts/b", "artifacts/c"] {
                put_of(b, d.path(), n, ItemKind::Artifact, 0, 100 * GB);
            }
            saman::lock(&calls).disk_free = [free_gb * GB].into();
            let there = || {
                let at = |n: &str| d.path().join("root/artifacts").join(n);
                ["a", "b", "c"]
                    .iter()
                    .filter(|n| eitri::fs::present(b, at(n)))
                    .count()
            };
            s.handle(
                b,
                Frame::JobWaiting {
                    yes: true,
                    disk_mib: Some((300 * GB) >> 20),
                },
            );
            assert_eq!(there() < 3, goes, "{free_gb} GB free: {} left", there());
        }
    })
    .unwrap();
}

/// [D] The work disk's health as the Linux platform reads it (a read-only flip) is what admission
/// refuses for, and the refusal is followed at once by the `disk` frame that says it, so the hub holds the job until a report
/// says the disk is fine. Every disk event after it (a job's end, an output commit) reports again while the refusal stands, and
/// no timer does.
#[test]
fn a_read_only_refusal_is_followed_by_the_disk_report_and_each_disk_event_reports_again() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        let fs = |read_only: bool| forseti::disk::FsReading {
            mount: "/".into(),
            fstype: "ext4".into(),
            free: 500 * GB,
            total: 1000 * GB,
            read_only,
            ..Default::default()
        };
        saman::lock(&calls).fs = vec![fs(true)];
        offer(b, &mut s);
        let frames = out.take();
        let at = |f: &Frame| match f {
            Frame::Refuse {
                reason: Some(forseti::WaitReason::DiskReadOnly),
                ..
            } => Some("refused"),
            Frame::Disk(r) if r.fs.iter().any(|f| f.read_only) => Some("read-only report"),
            _ => None,
        };
        assert_eq!(
            frames.iter().filter_map(at).collect::<Vec<_>>(),
            ["refused", "read-only report"],
            "{frames:?}"
        );
        // the disk is writable now, and the next disk event says so
        saman::lock(&calls).fs = vec![fs(false)];
        s.disk_event();
        let frames = out.take();
        assert!(
            frames
                .iter()
                .any(|f| matches!(f, Frame::Disk(r) if !r.fs.iter().any(|f| f.read_only))),
            "the disk event reports the writable disk: {frames:?}"
        );
    })
    .unwrap();
}

/// A job folder that was last used at the epoch, with its attempt's record; COLLECTED: the hub took its result.
fn old_folder(b: &saman::Blocking, d: &Path, job: &str, collected: bool) -> PathBuf {
    let rel = format!("jobs/{job}.1");
    put(b, d, &rel, ItemKind::JobFolder, 0);
    let dir = d.join("root").join(rel);
    attempts::write_meta(b, &dir, &attempts::tests::meta(job, None, collected)).unwrap();
    eitri::replace_file(b, &dir.join(RESULT), b"{}").unwrap();
    dir
}

/// [D] (the desktop, 2026-12-29: 504 job folders on a full disk, and a pass of 208 s) A disk event of a busy runner with a free
/// disk takes the job folders past their `keep`, pass after pass until none is left. One that the hub did not collect stays,
/// and so does the folder of the job that runs.
#[test]
fn a_job_end_takes_the_old_job_folders_while_another_job_runs() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        offer(b, &mut s);
        assert!(!s.live.is_empty(), "a job runs: {:?}", out.take());
        let root = d.path().join("root");
        let mut p = forseti::disk::policy::resolve(
            1000 * GB,
            MachineRole::Dedicated,
            &Default::default(),
            Default::default(),
        )
        .0;
        p.max_removals = 2;
        Register::open(b, &root).unwrap().set_policy(b, &p).unwrap();
        let old: Vec<PathBuf> = (0..5)
            .map(|n| old_folder(b, d.path(), &format!("old{n}"), true))
            .collect();
        let waits = old_folder(b, d.path(), "waits", false);
        out.take();
        assert!(s.disk_event() == Next::Go);
        let passes: Vec<usize> = out
            .take()
            .iter()
            .filter_map(|f| match f {
                Frame::Evicted { done, .. } => Some(done.len()),
                _ => None,
            })
            .collect();
        assert_eq!(passes, [2, 2, 1], "small steps");
        assert!(old.iter().all(|dir| !eitri::fs::present(b, dir)));
        assert!(eitri::fs::present(b, &waits), "its hub did not collect it");
        assert!(eitri::fs::present(b, attempts::dir(&root, "j1", 1)));
        assert!(!s.disk.event_owed, "nothing is left to do");
    })
    .unwrap();
}

/// [D] While a pass runs, `serve` answers the hub's ping.
#[test]
fn a_ping_is_answered_while_a_pass_runs() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        put(b, d.path(), "artifacts/old", ItemKind::Artifact, 0);
        s.calls.defer();
        assert!(s.guard_pass_now() == Next::Go);
        assert!(s.disk.pass.running());
        out.take();
        assert!(s.handle(b, Frame::Ping { at: 7, ms: 7000 }) == Next::Go);
        let frames = out.take();
        assert!(
            matches!(frames[..], [Frame::Pong { at: 7, .. }]),
            "{frames:?}"
        );
    })
    .unwrap();
}
