//! test-pattern: pure (D): `serve` against the fake platform on a manual clock with a time of day. The recording of the
//! disk's minutes: a read of its own at each whole minute while a job runs, one more at the job's end, and no way to a
//! decision.

use super::super::watch::Watch;
use super::*;
use forseti::disk_learn::Minute;
use jord::linux::probe::JobRead;

/// A whole minute of the clock, seconds since the epoch.
const MINUTE: u64 = 1_800_000_000;

fn on_clock() -> stund::Manual {
    stund::Manual::with_wall(UNIX_EPOCH + Duration::from_secs(MINUTE + 10))
}

/// Job j1 runs since 10 s after [`MINUTE`] on a runner with pressure files.
fn runs(b: &saman::Blocking, d: &Path) -> Started {
    let started = running_j1(b, d);
    saman::lock(&started.2).psi_trigger = true;
    started
}

/// All processes of j1 waited WAIT_MS for the disk so far.
fn waited(calls: &Shared<Calls>, wait_ms: u64) {
    let read = JobRead {
        io_full_us: wait_ms * 1000,
        ..JobRead::default()
    };
    saman::lock(calls).job_reads.insert("j1_1".into(), read);
}

/// The clock moves by BY, the link says a word, and the loop has its tick.
fn tick(b: &saman::Blocking, s: &mut Serve<Out>, clock: &stund::Manual, by: Duration) {
    clock.advance(by);
    s.last_frame = stund::Instant::now();
    assert!(s.tick(b) == Next::Go);
}

/// The result of j1, which ends now with what its job-exec wrote: END, its counters.
fn ends(
    b: &saman::Blocking,
    (s, out, _, up): &mut Started,
    d: &Path,
    end: serde_json::Value,
) -> serde_json::Value {
    out.take();
    let result = serde_json::json!({ "verdict": "Pass", "wall_s": 190.0, "disk_end": end });
    let file = attempts::dir(&d.join("root"), "j1", 1).join(RESULT);
    eitri::replace_file(b, &file, result.to_string().as_bytes()).unwrap();
    saman::lock(up).clear();
    assert!(s.pump(b, true) == Next::Go);
    out.take()
        .into_iter()
        .find_map(|f| match f {
            Frame::Finished { result, .. } => Some(result),
            _ => None,
        })
        .expect("the end of j1")
}

/// [D] A calm disk makes no event at all (no pressure rises, no job comes or ends), and each minute is measured all the
/// same; the last one is whole by what the job's own process read at its end. The hub gets the minutes and the time of the
/// launch, and not the raw counters.
#[test]
fn each_minute_of_a_job_is_measured_with_no_event() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let mut started = runs(b, d.path());
        // the first read is of the minute in which the job came
        waited(&started.2, 0);
        tick(b, &mut started.0, &clock, Duration::ZERO);
        for minute in 1..=3 {
            let left = started.0.disk_minute_wait().expect("a job runs");
            assert_eq!(left, Duration::from_secs(if minute == 1 { 50 } else { 60 }));
            waited(&started.2, minute * 1000);
            tick(b, &mut started.0, &clock, left);
        }
        clock.advance(Duration::from_secs(20));
        let end = serde_json::json!({
            "at_ms": (MINUTE + 200) * 1000, "wait_us": 3_500_000, "read": 7 << 20, "written": 0,
        });
        let result = ends(b, &mut started, d.path(), end);
        let minutes: Vec<Minute> = serde_json::from_value(result["disk_minutes"].clone()).unwrap();
        let of = |n: u64, ms: u64, wait_ms: u64| Minute {
            at: MINUTE + n * 60,
            ms,
            wait_ms,
            ..Minute::default()
        };
        let last = Minute {
            read_mib: 7,
            ..of(4, 20_000, 500)
        };
        assert_eq!(
            minutes,
            [
                of(1, 50_000, 1000),
                of(2, 60_000, 1000),
                of(3, 60_000, 1000),
                last
            ]
        );
        assert_eq!(result["launched_at"], MINUTE + 10);
        assert!(result.get("disk_end").is_none(), "{result}");
    })
    .unwrap();
}

/// [D] The loop wakes for the read of the minute only while a job runs, and only on a machine that has pressure files.
#[test]
fn the_minute_wakes_the_loop_only_while_a_job_runs() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, _, calls, _) = serve(b, d.path());
        saman::lock(&calls).psi_trigger = true;
        hello(b, &mut s);
        assert_eq!(s.disk_minute_wait(), None, "no job runs");

        let d = tempfile::tempdir().unwrap();
        let (mut s, _, calls, _) = running_j1(b, d.path());
        assert_eq!(s.disk_minute_wait(), None, "no pressure files");
        saman::lock(&calls).psi_trigger = true;
        // with no watch of the folders the loop has a beat, which would hide the deadline
        let (tx, _rx) = std::sync::mpsc::channel();
        let (folder, unit) = (
            super::super::Event::Changed,
            super::super::Event::UnitChanged,
        );
        match Watch::new(&d.path().join("root"), tx, folder, unit) {
            Ok(w) => s.watch = Some(w),
            Err(e) => {
                assert_eq!(e.kind(), std::io::ErrorKind::Unsupported, "{e}");
                return;
            }
        }
        tick(b, &mut s, &clock, Duration::from_secs(47));
        assert_eq!(s.disk_minute_wait(), Some(Duration::from_secs(3)));
        // nothing else is owed: the controller's own deadlines are not what this is about, and the ping is 10 s away
        (s.ready_due, s.look_due) = (false, false);
        (s.link.ctl, s.link.window_at) = (None, None);
        assert_eq!(s.next_wait(), Duration::from_secs(3));
    })
    .unwrap();
}

/// [D] The user pauses a job and lets it go between two reads: the minute says both that the job was held and that the time
/// was made by hand, though nothing is paused at the read.
#[test]
fn a_pause_between_two_reads_marks_the_minute() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let mut started = runs(b, d.path());
        let s = &mut started.0;
        tick(b, s, &clock, Duration::ZERO);
        let by = "you".to_string();
        s.handle(b, Frame::Freeze { r: jr(), by });
        clock.advance(Duration::from_secs(5));
        s.handle(b, Frame::Thaw { r: jr() });
        tick(b, s, &clock, Duration::from_secs(45));
        tick(b, s, &clock, Duration::from_secs(60));
        let result = ends(b, &mut started, d.path(), serde_json::Value::Null);
        let minutes: Vec<Minute> = serde_json::from_value(result["disk_minutes"].clone()).unwrap();
        let marks: Vec<(bool, bool)> = minutes.iter().map(|m| (m.frozen, m.by_hand)).collect();
        assert_eq!(marks, [(true, true), (false, false)]);
    })
    .unwrap();
}

/// [D] The recorded minutes say that a job only waits for the disk, minute after minute, and the runner takes and starts the
/// next one all the same.
#[test]
fn a_job_starts_beside_one_that_only_waits() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = runs(b, d.path());
        tick(b, &mut s, &clock, Duration::ZERO);
        for minute in 1..=5 {
            waited(&calls, minute * 60_000);
            tick(b, &mut s, &clock, Duration::from_secs(60));
        }
        let minutes = s.link.disk_minutes.ended("j1_1", MINUTE + 10, 0, None);
        let waits = minutes.expect("its minutes");
        assert_eq!(waits.len(), 5);
        assert!(waits.iter().all(|m| m.wait_ms >= m.ms), "{waits:?}");
        out.take();
        let r = JobRef {
            job: "j2".into(),
            attempt: 1,
            nonce: hofr::Nonce([2; 16]),
        };
        offer_and_start_as(b, &mut s, &out, &crate::serve::tests_spec(), &r);
        let frames = out.take();
        assert!(
            frames
                .iter()
                .any(|f| matches!(f, Frame::Started { r, .. } if r.job == "j2")),
            "{frames:?}"
        );
    })
    .unwrap();
}
