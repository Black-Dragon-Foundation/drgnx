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

/// [D] (the desktop's "-1261 MiB free for jobs", 2026-12-15) a machine with room for one job (2,152 MiB over its floor
/// for jobs of 1,200 MiB; at 4,096 MiB available or more the ladder does not stop admissions) admits the first job; its
/// state, before the job has launched, says less than a second job needs is free for jobs, so no pull of it asks for
/// one. Without the first's memory counted, the pull still said 2,152 MiB and both were admitted.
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
            scheduler: None,
            light: false,
        };
        let fake = super::platform::fake::Fake::new(d.path().join("run"));
        // the floor of a dedicated machine is 2048 MiB: 2,152 MiB are left for jobs, and the ladder's stop needs less
        // than 4,096 MiB available
        *saman::lock(&fake.avail_mib) = 4200;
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
        offer(&mut s, b, "j1");
        let first = out.take();
        assert!(
            matches!(first.first(), Some(Frame::Admit { .. })),
            "{first:?}"
        );
        // the controller's word after the first job: it holds (a second job of this size does not fit what is left with
        // the cache margin), so no pull of it asks the hub for one. The runner refuses nothing of this kind.
        let state = first.iter().rev().find_map(|f| match f {
            Frame::State { frame, .. } => Some(frame.state.clone()),
            _ => None,
        });
        assert!(
            matches!(state, Some(forseti::control::State::Hold(_))),
            "the state after the first job holds: {first:?}"
        );
        assert!(
            !first.iter().any(|f| matches!(f, Frame::Pull { .. })),
            "{first:?}"
        );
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
        probe: false,
        hold: Default::default(),
        expected: None,
        est: Default::default(),
        bundle: String::new(),
        unit: None,
        record: forseti::attempt::Attempt::restored("j1", 1, 700, 7, started),
        input_key: String::new(),
        slot: None,
        no_trace: None,
    }
}

/// [D] pure: an admitted attempt that has not launched counts in `running_of` with its whole reserve and no use yet,
/// from its admission time; a launched one counts as before.
#[test]
fn an_admitted_attempt_that_has_not_launched_counts_with_its_whole_reserve() {
    let meta = meta_of;
    let running =
        |m: &attempts::Meta| work::running_of(std::slice::from_ref(m), |_| None, |_| None);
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

/// [D] pure (proof ipf13, F8): a running attempt whose peak is far under its grant holds what the peak needs, young or
/// not, so the budget takes the next job; one that told no peak holds the grant.
#[test]
fn a_running_attempt_far_under_its_grant_gives_the_rest_back_to_the_budget() {
    let mut big = meta_of(Some(1));
    big.grant.reserve_mib = 20_000;
    big.grant.mem_cap_mib = 22_000;
    let held = |m: &attempts::Meta, peak: Option<u64>| {
        work::running_of(std::slice::from_ref(m), |_| Some(3000), |_| peak)[0].reserve_mib
    };
    assert_eq!(held(&big, Some(4000)), 5000, "peak 4000 at the margin");
    assert_eq!(held(&big, None), 20_000, "no peak told holds the grant");
    // an attempt that started just now is held alike: no half-of-its-time gate
    let mut young = meta_of(Some(u64::MAX / 4));
    young.grant = big.grant;
    assert_eq!(held(&young, Some(4000)), 5000, "young holds its peak too");
}

/// [D] pure (F8): a young attempt of a key whose p95 peak is 8 GB holds that p95 at the margin from its start, though its
/// first peak is 300 MiB (a cold build begins small and grows); a key with a small p95 holds little.
#[test]
fn a_young_attempt_of_a_key_with_history_holds_its_p95_from_its_start() {
    let mut m = meta_of(Some(u64::MAX / 4));
    m.grant.reserve_mib = 20_000;
    m.grant.mem_cap_mib = 22_000;
    let held = |m: &attempts::Meta, peak: Option<u64>| {
        work::running_of(std::slice::from_ref(m), |_| Some(300), |_| peak)[0].reserve_mib
    };
    let expected = |p95: u64| forseti::Expected {
        minutes: 10.0,
        cpu: 1.0,
        mem_p95_mib: Some(p95),
        io_p95_mbps: None,
    };
    m.expected = Some(expected(8000));
    assert_eq!(held(&m, Some(300)), 10_000, "8000 at 1.25, from the start");
    m.expected = Some(expected(500));
    assert_eq!(held(&m, Some(300)), 2048, "a small p95 holds the floor");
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

/// [D] (`jobs start --force`) a workstation on battery refuses a job (`OnBattery`); the job the hub marked `forced` in
/// its spec (`derived.forced`) is admitted there, and the next one without the mark is refused again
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
            scheduler: None,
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
            scheduler: None,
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
