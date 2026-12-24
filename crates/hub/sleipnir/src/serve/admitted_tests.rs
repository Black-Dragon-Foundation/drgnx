//! An admitted attempt holds its memory from its admission, not from its launch (runners audit F1, repair batch 0b):
//! between the two it waits for its slot, its image and its sync, and the next offer must see the memory as taken.
//!
//! test-pattern: [D] `serve` driven by hand over the fake machine; no clock.

use super::*;
use crate::proto::{FrameReader, Nonce};
use std::sync::{Arc, Mutex};

/// What `serve` wrote, shared with the test.
#[derive(Clone, Default)]
struct Out(Arc<Mutex<Vec<u8>>>);

impl Write for Out {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        saman::lock(&self.0).extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Out {
    /// The frames written since the last call.
    fn take(&self) -> Vec<Frame> {
        let bytes = std::mem::take(&mut *saman::lock(&self.0));
        let mut r = FrameReader::new(&bytes[..]);
        let mut v = vec![];
        while let Some(f) = r.read().unwrap() {
            v.push(f);
        }
        v
    }
}

/// What each offer of these tests needs, MiB (a fixed size: the grant is this, whatever the budget).
const NEED_MIB: u64 = 1200;

fn offer(s: &mut Serve<Out>, b: &saman::Blocking, job: &str) {
    let mut spec = tests_spec();
    spec.mem_mib = forseti::Range {
        min: NEED_MIB,
        max: NEED_MIB,
    };
    s.handle(
        b,
        Frame::Job {
            r: JobRef {
                job: job.into(),
                attempt: 1,
                nonce: Nonce([1; 16]),
            },
            spec: Box::new(spec),
            priority: forseti::Priority::P3,
            expected: None,
            input_key: String::new(),
            head: None,
            est: super::warm_est(NEED_MIB),
        },
    );
}

/// [D] (the desktop's "-1261 MiB free for jobs", 2026-12-15) a machine with room for one job (3,300 MiB free; a
/// dedicated machine keeps no floor term, its one margin is the cache margin: M6 of the 2026-12-21 audit) admits the
/// first job; a pull before the job has launched says less than a second job needs is free for jobs (the runner's one
/// free figure counts every admitted attempt's owed room). Without the first's memory counted, the pull still said
/// 3,300 MiB and both were admitted.
#[test]
fn a_pull_before_the_first_job_launches_sees_the_firsts_memory_taken() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let cfg = crate::serve::Config {
            root: d.path().join("root"),
            prefix: "t".into(),
            hub_id: "hubA".into(),
            name: "fake".into(),
            watchdog: None,
            allow: Default::default(),
            io_pct: None,
            island: None,
            features: vec![],
            exe: None,
            light: false,
        };
        let fake = super::platform::fake::Fake::new(d.path().join("run"));
        // a dedicated machine has no floor term: 3,300 MiB are free for jobs, enough for one job's 1,200 MiB with the
        // cache margin of 1,024 MiB (the one room formula), not for two
        *saman::lock(&fake.avail_mib) = 3300;
        let out = Out::default();
        let mut s = Serve::with_platform(b, cfg, out.clone(), Box::new(fake)).unwrap();
        s.machine(b, forseti::MachineRole::Dedicated, Default::default());
        s.handle(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        );
        // an offer is judged on the state frame the hub heard: the first look sends it (Task 15)
        s.ready(b);
        out.take();
        offer(&mut s, b, "j1");
        let first = out.take();
        assert!(
            matches!(first.first(), Some(Frame::Admit { .. })),
            "{first:?}"
        );
        // the answer is the admit only; a pull after it, before the job launches or is read, counts the job's owed room
        // (its estimate less its read use, 0): no pull says the 3,300 MiB are still free
        assert!(
            !first.iter().any(|f| matches!(f, Frame::State { .. })),
            "the answer is the admit only: {first:?}"
        );
        let pulls: Vec<i64> = first
            .iter()
            .filter_map(|f| match f {
                Frame::Pull {
                    free_for_jobs_mib, ..
                } => Some(*free_for_jobs_mib),
                _ => None,
            })
            .collect();
        assert!(
            pulls.iter().all(|f| *f <= 3300 - 1024),
            "the first job's memory is taken: {first:?}"
        );
    })
    .unwrap();
}

/// [D] (desktop, 2026-12-22: three jobs "fit, but the runner has not asked" while an admission stood behind a syncfs)
/// an admission is measured: its attempt's phases name `admit`, the time the offer's call ran, next to the checkout and
/// the borrow, so `jobs check` shows a slow admission.
#[test]
fn an_admission_notes_its_phase() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let cfg = crate::serve::Config {
            root: d.path().join("root"),
            prefix: "t".into(),
            hub_id: "hubA".into(),
            name: "fake".into(),
            watchdog: None,
            allow: Default::default(),
            io_pct: None,
            island: None,
            features: vec![],
            exe: None,
            light: false,
        };
        let fake = super::platform::fake::Fake::new(d.path().join("run"));
        *saman::lock(&fake.avail_mib) = 8000;
        let out = Out::default();
        let mut s = Serve::with_platform(b, cfg, out.clone(), Box::new(fake)).unwrap();
        s.machine(b, forseti::MachineRole::Dedicated, Default::default());
        s.handle(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        );
        s.ready(b);
        out.take();
        offer(&mut s, b, "j1");
        let first = out.take();
        assert!(
            matches!(first.first(), Some(Frame::Admit { .. })),
            "{first:?}"
        );
        let dir = s
            .live
            .get(&("j1".to_string(), 1))
            .map(|l| l.dir.clone())
            .unwrap();
        let phases: Vec<String> = crate::jobs::phases::read(b, &dir)
            .into_iter()
            .map(|r| r.phase)
            .collect();
        assert_eq!(phases, vec!["admit".to_string()], "{phases:?}");
    })
    .unwrap();
}

/// The settle views in FRAMES, in order.
fn settles(frames: &[Frame]) -> Vec<Vec<String>> {
    frames
        .iter()
        .filter_map(|f| match f {
            Frame::Settle { folders } => Some(folders.iter().map(|w| w.folder.clone()).collect()),
            _ => None,
        })
        .collect()
}

/// [D] (standard rule 5; manager 2026-12-22: no stale mirror) the runner tells the hub its settle view whole: after each
/// `hello` (a link that starts again gets all of it), and after a look only when it changed.
#[test]
fn the_settle_view_goes_whole_at_each_hello_and_on_change() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let cfg = crate::serve::Config {
            root: d.path().join("root"),
            prefix: "t".into(),
            hub_id: "hubA".into(),
            name: "fake".into(),
            watchdog: None,
            allow: Default::default(),
            io_pct: None,
            island: None,
            features: vec![],
            exe: None,
            light: false,
        };
        let fake = super::platform::fake::Fake::new(d.path().join("run"));
        *saman::lock(&fake.avail_mib) = 8000;
        let out = Out::default();
        let mut s = Serve::with_platform(b, cfg, out.clone(), Box::new(fake)).unwrap();
        s.machine(b, forseti::MachineRole::Dedicated, Default::default());
        let hello = || Frame::Hello {
            version: PROTO_VERSION,
            hub_id: "hubA".into(),
        };
        s.handle(b, hello());
        assert_eq!(
            settles(&out.take()),
            vec![Vec::<String>::new()],
            "the hello sends the view, empty"
        );
        let look = || super::merges::Look {
            folders: vec![forseti::settle::FolderFact {
                id: "f1".into(),
                kind: forseti::settle::Kind::Busy,
                depth: 1,
                entries: 10,
                rates: None,
            }],
            ..Default::default()
        };
        s.merges_looked(look());
        assert_eq!(
            settles(&out.take()),
            vec![vec!["f1".to_string()]],
            "a change goes"
        );
        s.merges_looked(look());
        assert!(settles(&out.take()).is_empty(), "no change: nothing goes");
        s.handle(b, hello());
        // the hello's own look (no pool in this test) may follow with its change; the hello's frame comes first, whole
        assert_eq!(
            settles(&out.take()).first().cloned(),
            Some(vec!["f1".to_string()]),
            "a new hello sends it whole"
        );
    })
    .unwrap();
}

/// [D] (c45 item a; the allocator design 5.2) the runner's pull reads `takes_pulls` on the state frame it sent: a drain
/// for another head with no backfill window ends the pull and sends none; the same drain with a window pulls again.
#[test]
fn a_draining_runner_pulls_only_with_a_backfill_window() {
    use forseti::control::{Backfill, Reason, State};
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let cfg = crate::serve::Config {
            root: d.path().join("root"),
            prefix: "t".into(),
            hub_id: "hubA".into(),
            name: "fake".into(),
            watchdog: None,
            allow: Default::default(),
            io_pct: None,
            island: None,
            features: vec![],
            exe: None,
            light: false,
        };
        let fake = super::platform::fake::Fake::new(d.path().join("run"));
        *saman::lock(&fake.avail_mib) = 30_000;
        let out = Out::default();
        let mut s = Serve::with_platform(b, cfg, out.clone(), Box::new(fake)).unwrap();
        s.machine(b, forseti::MachineRole::Dedicated, Default::default());
        s.handle(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        );
        s.ready(b);
        out.take();
        let pulls = |frames: &[Frame]| {
            frames
                .iter()
                .filter(|f| matches!(f, Frame::Pull { .. }))
                .count()
        };
        let mut drain = s.link.ctl.as_ref().unwrap().sent.clone().unwrap();
        drain.state = State::Hold(Reason::Drain {
            head: forseti::JobId("head".into()),
        });
        drain.backfill = None;
        s.link.ctl.as_mut().unwrap().sent = Some(drain.clone());
        let _next = s.fill_pull();
        assert_eq!(pulls(&out.take()), 0, "a drain with no window takes no job");
        drain.backfill = Some(Backfill {
            before_s: 600,
            spare_mib: 0,
        });
        s.link.ctl.as_mut().unwrap().sent = Some(drain);
        let _next = s.fill_pull();
        assert_eq!(pulls(&out.take()), 1, "a backfill window pulls");
    })
    .unwrap();
}

fn meta_of(started: Option<u64>) -> attempts::Meta {
    attempts::Meta {
        hub_id: "hubA".into(),
        r: JobRef {
            job: "j1".into(),
            attempt: 1,
            nonce: Nonce([1; 16]),
        },
        spec: tests_spec(),
        priority: forseti::Priority::P3,
        grant: forseti::Grant {
            cores: 1,
            mem_cap_mib: 900,
            reserve_mib: 700,
        },
        jobs: 1,
        expected: None,
        est: Default::default(),
        bundle: String::new(),
        unit: None,
        record: forseti::attempt::Attempt::restored("j1", 1, 700, 7, started),
        input_key: String::new(),
        slot: None,
        no_trace: None,
        test_job: false,
    }
}

/// [D] pure: an admitted attempt that has not launched counts in `running_of` with its whole reserve and no use yet,
/// from its admission time; a launched one counts as before.
#[test]
fn an_admitted_attempt_that_has_not_launched_counts_with_its_whole_reserve() {
    let meta = meta_of;
    let running = |m: &attempts::Meta| work::running_of(std::slice::from_ref(m), |_| None);
    let waiting = running(&meta(None));
    assert_eq!(waiting.len(), 1, "an admitted attempt counts");
    assert_eq!(
        (
            waiting[0].reserve_mib,
            waiting[0].current_mib,
            waiting[0].started
        ),
        (700, 0, 7)
    );
    let launched = running(&meta(Some(9)));
    assert_eq!((launched[0].reserve_mib, launched[0].started), (700, 9));
}

/// [D] pure (the restart story of an attempt's record): what the folder says of an attempt is its record's phase. One that
/// was admitted and never launched is swept (the launch state was in the memory that is gone) and holds nothing; a launched
/// one whose unit is gone failed and one that has its result finished, and each keeps its result for the hub and holds
/// nothing; a running one is as it was, a hold with its deadline too; one that is closed stays closed. Settling twice is
/// settling once.
#[test]
fn what_the_folder_says_of_an_attempt_is_its_records_phase() {
    use forseti::attempt::{Cause, Phase, Release};
    let settled = |phase: Phase, state: AttemptState| {
        let mut m = meta_of(None);
        m.record.phase = phase;
        m.settle(state, 20).unwrap();
        let once = m.record.clone();
        m.settle(state, 21).unwrap();
        assert_eq!(m.record, once, "settled twice is settled once");
        m
    };
    let started = Phase::Started { at: 9 };
    let swept = settled(Phase::Admitted { at: 7 }, AttemptState::Lost);
    assert_eq!(
        swept.record.phase,
        Phase::Closed {
            why: Release::Swept
        }
    );
    assert_eq!(forseti::attempt::held_mib([&swept.record]), 0);
    let failed = settled(started, AttemptState::Lost);
    assert_eq!(
        failed.record.phase,
        Phase::Kept {
            cause: Cause::Failed
        }
    );
    let done = settled(started, AttemptState::Finished);
    assert_eq!(
        done.record.phase,
        Phase::Kept {
            cause: Cause::Finished
        }
    );
    assert_eq!(forseti::attempt::held_mib([&done.record]), 0);
    let running = settled(started, AttemptState::Running);
    assert_eq!(running.record.phase, started);
    let held = Phase::Held {
        launched: 9,
        until: 99,
    };
    assert_eq!(settled(held, AttemptState::Running).record.phase, held);
    let waiting = settled(Phase::Admitted { at: 7 }, AttemptState::Running);
    assert_eq!(waiting.record.phase, Phase::Admitted { at: 7 });
    let closed = Phase::Closed {
        why: Release::Collected,
    };
    assert_eq!(settled(closed, AttemptState::Finished).record.phase, closed);
}

/// [D] (the user, 2026-12-23) a shared runner on battery admits a job. With its pause set (the hub's `rules` frame) it
/// refuses one (`OnBattery`), and it still does after a `machine` frame with other settings; the job the hub marked
/// `forced` in its spec (`derived.forced`, `jobs start --force`) is admitted there, and the next one without the mark is
/// refused again
#[test]
fn a_forced_offer_is_admitted_on_battery_and_an_ordinary_one_is_not() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let cfg = crate::serve::Config {
            root: d.path().join("root"),
            prefix: "t".into(),
            hub_id: "hubA".into(),
            name: "fake".into(),
            watchdog: None,
            allow: Default::default(),
            io_pct: None,
            island: None,
            features: vec![],
            exe: None,
            light: false,
        };
        let fake = super::platform::fake::Fake::new(d.path().join("run"));
        *saman::lock(&fake.avail_mib) = 20_000;
        saman::lock(&fake.calls).on_battery = true;
        let out = Out::default();
        let mut s = Serve::with_platform(b, cfg, out.clone(), Box::new(fake)).unwrap();
        s.machine(b, forseti::MachineRole::Shared, Default::default());
        s.handle(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        );
        out.take();
        let offer_as = |s: &mut Serve<Out>, job: &str, forced: bool| {
            let mut spec = tests_spec();
            spec.mem_mib = forseti::Range {
                min: NEED_MIB,
                max: NEED_MIB,
            };
            spec.derived.forced = forced;
            s.handle(
                b,
                Frame::Job {
                    r: JobRef {
                        job: job.into(),
                        attempt: 1,
                        nonce: Nonce([1; 16]),
                    },
                    spec: Box::new(spec),
                    priority: forseti::Priority::P3,
                    expected: None,
                    input_key: String::new(),
                    head: None,
                    est: super::warm_est(512),
                },
            );
            out.take()
        };
        let free = offer_as(&mut s, "j0", false);
        assert!(
            matches!(free.first(), Some(Frame::Admit { .. })),
            "the default: {free:?}"
        );
        s.handle(
            b,
            Frame::Rules {
                battery_ok: false,
                heavy_until: None,
            },
        );
        s.machine(b, forseti::MachineRole::Shared, Default::default());
        out.take();
        let plain = offer_as(&mut s, "j1", false);
        assert!(
            matches!(
                plain.first(),
                Some(Frame::Refuse {
                    reason: Some(forseti::WaitReason::OnBattery),
                    ..
                })
            ),
            "{plain:?}"
        );
        let forced = offer_as(&mut s, "j2", true);
        assert!(
            matches!(forced.first(), Some(Frame::Admit { .. })),
            "{forced:?}"
        );
        let again = offer_as(&mut s, "j3", false);
        assert!(
            matches!(
                again.first(),
                Some(Frame::Refuse {
                    reason: Some(forseti::WaitReason::OnBattery),
                    ..
                })
            ),
            "{again:?}"
        );
    })
    .unwrap();
}

/// [D] (audit A9, 2026-12-18) the hub's health canary uses the bundle's helpers: a `serve` that runs from a bundle (its
/// binary is named `sleipnir`) that lacks `drgnx-key` or `drgnx-njosn` refuses the canary, naming the file, so that the
/// health check fails with the file's name and not later, at the first keyed or traced job; with both there, it admits.
#[test]
fn a_canary_is_refused_naming_a_bundle_helper_that_is_missing() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let bundle = d.path().join("bundle");
        eitri::fs::create_dir_all(b, &bundle).unwrap();
        eitri::replace_file(b, &bundle.join("sleipnir"), b"s").unwrap();
        eitri::replace_file(b, &bundle.join("drgnx-key"), b"k").unwrap();
        let cfg = crate::serve::Config {
            root: d.path().join("root"),
            prefix: "t".into(),
            hub_id: "hubA".into(),
            name: "fake".into(),
            watchdog: None,
            allow: Default::default(),
            io_pct: None,
            island: None,
            features: vec![],
            exe: Some(bundle.join("sleipnir")),
            light: false,
        };
        let fake = super::platform::fake::Fake::new(d.path().join("run"));
        *saman::lock(&fake.avail_mib) = 20_000;
        let out = Out::default();
        let mut s = Serve::with_platform(b, cfg, out.clone(), Box::new(fake)).unwrap();
        s.machine(b, forseti::MachineRole::Dedicated, Default::default());
        s.handle(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        );
        out.take();
        let canary = |s: &mut Serve<Out>, job: &str| {
            let mut spec = tests_spec();
            spec.kind = forseti::Kind::Canary;
            s.handle(
                b,
                Frame::Job {
                    r: JobRef {
                        job: job.into(),
                        attempt: 1,
                        nonce: Nonce([1; 16]),
                    },
                    spec: Box::new(spec),
                    priority: forseti::Priority::P1,
                    expected: None,
                    input_key: String::new(),
                    head: None,
                    est: super::warm_est(512),
                },
            );
            out.take()
        };
        let first = canary(&mut s, "c1");
        let Some(Frame::Refuse { why, .. }) = first.first() else {
            panic!("a canary against a bundle without drgnx-njosn: {first:?}");
        };
        assert!(why.contains("drgnx-njosn"), "{why}");
        eitri::replace_file(b, &bundle.join("drgnx-njosn"), b"n").unwrap();
        // the view wrapper is a helper too
        let third = canary(&mut s, "c3");
        let Some(Frame::Refuse { why, .. }) = third.first() else {
            panic!("a canary against a bundle without drgnx-view: {third:?}");
        };
        assert!(why.contains("drgnx-view"), "{why}");
        eitri::replace_file(b, &bundle.join("drgnx-view"), b"v").unwrap();
        let second = canary(&mut s, "c2");
        assert!(
            matches!(second.first(), Some(Frame::Admit { .. })),
            "{second:?}"
        );
    })
    .unwrap();
}

/// [D] (audit A3) The fields that `attempt.json` cannot be read without are the ones it had when this test was written;
/// every field added since has a default. A runner that starts again over the folders of a running attempt of the build
/// before it reads them (a new required field would end the attempt as unreadable).
#[test]
fn a_new_field_of_attempt_json_has_a_default() {
    assert_eq!(
        crate::shape::required(&meta_of(None)),
        [
            "bundle", "grant", "hub_id", "priority", "r", "record", "spec"
        ],
        "a field added to attempt.json needs #[serde(default)]"
    );
}
