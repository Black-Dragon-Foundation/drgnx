//! A traced job's recording through job-exec (docs/plans/drgnx/2026-12-17-recorded-keys-phase1.md, Task 9, `r11`): real
//! processes stand for the helper; no podman.

use super::*;
use crate::helper::recorder::empty;
use forseti::recorded::{NoTraceReason, Outcome, Recorded};

fn record_spec() -> RecordSpec {
    RecordSpec {
        nonce: 1,
        untraced: None,
        mounts: njosn::MountTable::default(),
        trace: forseti::recorded::TraceSpec::default(),
        tables_dir: None,
        maps: vec![],
        lowers: vec![],
    }
}

/// A stand-in helper: `sh` with SCRIPT, started as job-exec starts the real one (stdout a pipe, stdin a pipe), with its
/// `ready` line read.
fn stand_in(b: &saman::Blocking, script: &str) -> Helper {
    let spec = draugr::Spec {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), script.into()],
        env: vec![],
        cwd: None,
        stdin_null: false,
        pass_fds: vec![],
        new_session: false,
    };
    let opts = draugr::Opts {
        stdout: draugr::Redirect::Pipe,
        ..draugr::Opts::default()
    };
    let mut child = draugr::spawn_direct(b, &spec, &opts).unwrap();
    let mut out = io::BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    io::BufRead::read_line(&mut out, &mut line).unwrap();
    assert!(line.starts_with("ready "), "{line:?}");
    Helper {
        child,
        stdout: Some(out),
    }
}

fn traced_spec(log: &Path) -> JobExec {
    JobExec {
        helper: Some(HelperSpec {
            record: Some(record_spec()),
            ..HelperSpec::default()
        }),
        ..spec(log)
    }
}

/// R11: a helper that is killed while the job runs gives `infra: recorder`, and the result holds no recording.
#[test]
fn r11_a_killed_helper_gives_infra_recorder() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("a3f.1.log");
        eitri::replace_file(b, &log, b"").unwrap();
        let mut h = stand_in(b, "echo ready 1; exec sleep 600");
        h.child.kill().unwrap();
        let ended = h.end();
        assert!(ended.died, "a killed helper died");
        assert!(ended.recorded.is_none());
        let s = traced_spec(&log);
        let seen = Seen {
            exit_code: Some(0),
            recorder_gone: ended.recorded.is_none(),
            ..Default::default()
        };
        let st = CgroupStat::default();
        let r = judge_run(b, d.path(), &s, &seen, &st, &st, Duration::from_secs(1));
        assert_eq!(
            (&r.verdict, r.infra.as_deref()),
            (&Verdict::Infra("recorder".into()), Some("infra: recorder"))
        );
        assert!(r.recorded.is_none());
        assert!(!serde_json::to_string(&r).unwrap().contains("recorded"));
    })
    .unwrap();
}

/// A recorder that dies while the job runs ends job-exec's wait at once: the job is not left to run untraced, with each
/// notified call of its tree refused.
#[test]
fn a_recorder_that_dies_wakes_the_wait_on_the_job() {
    saman::entry(|b| {
        let mut job = stand_in(b, "echo ready 1; exec sleep 600");
        let mut h = stand_in(b, "echo ready 1; exec sleep 600");
        let wait = job_wait(job.child.id(), Some(&h)).unwrap();
        assert!(!recorder_ended(Some(&mut h)));
        h.child.kill().unwrap();
        // the bound is only for the red: the green ends by the helper's end
        let woke = wait.until(b, Duration::from_secs(60));
        assert!(woke.changed && !woke.exit, "{woke:?}");
        assert!(recorder_ended(Some(&mut h)));
        job.child.kill().unwrap();
        drop((job.end(), h.end()));
    })
    .unwrap();
}

/// A helper that ends the way it should sends its recording on its stdout, and job-exec reads it.
#[test]
fn the_recording_line_of_a_helper_is_read_at_its_end() {
    saman::entry(|b| {
        let want: Recorded = empty(Outcome::Untraced(NoTraceReason::NoAccess));
        let json = serde_json::to_string(&want).unwrap();
        let h = stand_in(
            b,
            &format!("echo ready 1; cat > /dev/null; echo 'recorded {json}'"),
        );
        let ended = h.end();
        assert!(!ended.died);
        assert_eq!(ended.recorded, Some(want));
    })
    .unwrap();
}

/// A recording makes the result carry it, and a job whose recorder is not gone keeps its own verdict.
#[test]
fn a_job_whose_recorder_is_not_gone_keeps_the_verdict_of_its_exit() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("a3f.1.log");
        eitri::replace_file(b, &log, b"").unwrap();
        let s = traced_spec(&log);
        let seen = Seen {
            exit_code: Some(1),
            ..Default::default()
        };
        let st = CgroupStat::default();
        let r = judge_run(b, d.path(), &s, &seen, &st, &st, Duration::from_secs(1));
        assert_eq!(r.verdict, Verdict::Red);
    })
    .unwrap();
}
