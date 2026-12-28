//! test-pattern: pure (D): `serve` against the fake platform on a manual clock. A job's time has one owner, its job-exec: what
//! `serve` answers the hub's ask of a silent attempt, and what ends an attempt whose job-exec hangs or is gone.

use super::pause::{on_clock, starts};
use super::*;
use forseti::Priority;

/// The hub's ask for a word of `j1`; what `serve` sent for it.
fn asked(b: &saman::Blocking, (s, out): (&mut Serve<Out>, &Out)) -> Vec<Frame> {
    out.take();
    s.handle(
        b,
        Frame::Attach {
            r: jr(),
            log_offset: 0,
        },
    );
    out.take()
}

/// Whether FRAMES say that `j1` lives, with no word of CPU use.
fn lives(frames: &[Frame]) -> bool {
    frames
        .iter()
        .any(|f| matches!(f, Frame::Active { r, cpu: false } if *r == jr()))
}

/// The result of `j1` that FRAMES tell the hub.
fn finished(frames: Vec<Frame>) -> Option<serde_json::Value> {
    frames.into_iter().find_map(|f| match f {
        Frame::Finished { r, result } if r == jr() => Some(result),
        _ => None,
    })
}

/// A `serve` with `j1` started now, and the time limit of `j1`, seconds.
fn running(b: &saman::Blocking, d: &Path) -> (Started, u64) {
    let (mut s, out, calls, up) = serve(b, d);
    hello(b, &mut s);
    s.ready(b);
    out.take();
    starts(b, (&mut s, &out), &jr(), Priority::P3, "");
    let limit = s.find(&jr()).unwrap().meta.spec.timeout_s;
    ((s, out, calls, up), limit)
}

/// [D] A job-exec that hangs does not end its job at the time box. The hub's ask within a minute of that is answered with a
/// sign of life; the next one ends the attempt here: the verdict that job-exec owed, and the end of job-exec too.
#[test]
fn a_job_exec_that_hangs_is_ended_at_the_hubs_ask() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let ((mut s, out, calls, _), limit) = running(b, d.path());
        clock.advance(Duration::from_secs(limit + 30));
        assert!(lives(&asked(b, (&mut s, &out))));
        assert!(saman::lock(&calls).ended.is_empty());
        clock.advance(Duration::from_secs(31));
        assert!(!lives(&asked(b, (&mut s, &out))));
        assert_eq!(saman::lock(&calls).ended, vec!["j1_1".to_string()]);
        s.pump(b, true);
        let result = finished(out.take()).expect("a finished frame");
        assert_eq!(result["verdict"], "Timeout", "{result}");
    })
    .unwrap();
}

/// [D] The time that the user paused a job is no run time: the job has its whole limit after it, and the hub's ask during the
/// pause is answered, however long the pause is.
#[test]
fn a_paused_job_is_never_past_its_time() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let ((mut s, out, calls, _), limit) = running(b, d.path());
        s.user_pause(&jr(), "you".into());
        clock.advance(Duration::from_secs(20 * limit + 600));
        assert!(lives(&asked(b, (&mut s, &out))), "while it is paused");
        s.user_resume(&jr());
        clock.advance(Duration::from_secs(limit));
        assert!(lives(&asked(b, (&mut s, &out))), "its limit after it");
        assert!(saman::lock(&calls).ended.is_empty());
        clock.advance(Duration::from_secs(61));
        assert!(!lives(&asked(b, (&mut s, &out))));
        assert_eq!(saman::lock(&calls).ended, vec!["j1_1".to_string()]);
    })
    .unwrap();
}

/// [D] A job-exec that was killed ends its attempt by the event of its unit's end, with no time limit: the hub hears it, and
/// the attempt is no longer held here, so the cleanup of that end may take what it left.
#[test]
fn a_job_exec_that_is_gone_ends_its_attempt() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let ((mut s, out, _, up), _) = running(b, d.path());
        asked(b, (&mut s, &out));
        saman::lock(&up).clear();
        s.pump(b, true);
        let result = finished(out.take()).expect("a finished frame");
        assert_eq!(result["infra"], "infra: killed", "{result}");
        assert!(s.find(&jr()).is_none());
    })
    .unwrap();
}
