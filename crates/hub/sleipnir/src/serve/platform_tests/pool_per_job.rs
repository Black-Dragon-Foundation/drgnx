//! The jobserver is one fifo per job, sized together from the one budget (`forseti::alloc::share`), and a job's memory cap
//! is raised before its tokens (`forseti::alloc::pool_cap`): a job given more tokens in the middle of a build is never
//! `oom`-killed while the machine has room.
//!
//! test-pattern: [D] `serve` driven by hand on the fake platform (8 cores, 32 GiB).

use super::*;
use crate::linux::jobserver::FIFO;

/// The fifo of JOB under the test's runner folder.
fn fifo_of(d: &Path, job: &str) -> PathBuf {
    d.join("root").join("jobserver").join(job).join(FIFO)
}

/// Offers JOB (a job that takes part) at PRIORITY and starts it.
fn start_job(
    b: &saman::Blocking,
    s: &mut Serve<Out>,
    out: &Out,
    job: &str,
    priority: forseti::Priority,
) {
    let mut spec = super::super::tests_spec();
    spec.derived.jobserver = true;
    // a stage writes no maximum: the machine's room is its ceiling
    spec.mem_mib.max = forseti::ceiling::AUTO;
    let r = JobRef {
        job: job.into(),
        attempt: 1,
        nonce: crate::proto::Nonce([1; 16]),
    };
    s.handle(
        b,
        Frame::Offer {
            r: r.clone(),
            spec: Box::new(spec),
            priority,
            expected: None,
            input_key: String::new(),
            grant_hint: None,
            sizing: None,
        },
    );
    let frames = out.take();
    assert!(
        frames
            .iter()
            .any(|f| matches!(f, Frame::Admit { r, .. } if r.job == job)),
        "{job}: {frames:?}"
    );
    s.handle(
        b,
        Frame::Start {
            r,
            image: Some("img".into()),
            env: vec![],
            net_hosts: vec![],
            net: vec![],
            pins: vec![],
            parser: String::new(),
        },
    );
    out.take();
}

/// The cap serve holds for JOB's attempt now, MiB.
fn cap_of(s: &Serve<Out>, job: &str) -> u64 {
    s.live
        .iter()
        .find(|(k, _)| k.0 == job)
        .map(|(_, l)| l.meta.grant.mem_cap_mib)
        .expect("a live attempt")
}

/// What a job with TOKENS at most may need, MiB: the invariant that no burst of processes passes the cap.
fn need_of(s: &Serve<Out>, job: &str) -> u64 {
    let e = &s.pool_jobs[job];
    let units: Vec<(String, u64)> = e.units.iter().map(|u| (String::new(), *u)).collect();
    forseti::alloc::pool_cap(
        e.base_mib,
        e.parallelism(),
        &units,
        s.sizing.unit_mib,
        u64::MAX,
    )
}

/// [D] Each job that takes part has its own fifo, in its own folder: no job reads another's tokens, and the old shared
/// fifo is not made.
#[test]
fn each_job_in_the_jobserver_has_its_own_fifo() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        start_job(b, &mut s, &out, "j1", forseti::Priority::P3);
        start_job(b, &mut s, &out, "j2", forseti::Priority::P3);
        let there = |p: PathBuf| eitri::fs::exists(b, p).unwrap();
        assert!(there(fifo_of(d.path(), "j1")));
        assert!(there(fifo_of(d.path(), "j2")));
        assert!(
            !there(d.path().join("root").join("jobserver").join(FIFO)),
            "the shared fifo is gone"
        );
    })
    .unwrap();
}

/// [D] (F2: the cap and the pool use one number) The cap of a job goes up BEFORE the tokens reach its fifo: at the moment
/// of the resize the fifo is empty, and after the sizing it holds the tokens the cap was raised for.
#[test]
fn the_cap_is_raised_before_the_tokens_reach_the_job() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        saman::lock(&calls)
            .fifos
            .insert("j1".into(), fifo_of(d.path(), "j1"));
        start_job(b, &mut s, &out, "j1", forseti::Priority::P3);
        s.ready(b);
        let base = s.pool_jobs["j1"].base_mib;
        let seen = saman::lock(&calls).resizes.clone();
        let raise = seen
            .iter()
            .find(|r| r.2 > base)
            .unwrap_or_else(|| panic!("the cap was never raised above {base}: {seen:?}"));
        assert_eq!(
            raise.3,
            Some(0),
            "a token was in the fifo before the cap: {seen:?}"
        );
        let fifo = rustix::fs::open(
            fifo_of(d.path(), "j1"),
            rustix::fs::OFlags::RDWR | rustix::fs::OFlags::NONBLOCK,
            rustix::fs::Mode::empty(),
        )
        .unwrap();
        let held = rustix::io::ioctl_fionread(&fifo).unwrap();
        assert!(held >= 1, "the tokens followed the cap");
        assert!(cap_of(&s, "j1") >= need_of(&s, "j1"));
    })
    .unwrap();
}

/// [D] (F2) A job given more tokens in the middle of a build, because another job ended or arrived, never holds tokens
/// its cap cannot carry: after each look, the cap of every job covers the tokens it may hold, and the job of a higher
/// priority is served first, without a cap going down.
#[test]
fn a_job_given_more_tokens_mid_build_always_has_the_cap_for_them() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        // the fake reads the fifo's tokens at each resize
        saman::lock(&calls)
            .fifos
            .insert("j1".into(), fifo_of(d.path(), "j1"));
        start_job(b, &mut s, &out, "j1", forseti::Priority::P4);
        for n in [2, 6] {
            saman::lock(&calls).rustc = n;
            s.ready(b);
            assert!(
                s.pool_jobs["j1"].parallelism() >= 2,
                "a lone job gets spare tokens"
            );
            assert!(cap_of(&s, "j1") >= need_of(&s, "j1"), "look {n}");
        }
        let alone = s.pool_jobs["j1"].parallelism();
        // a P2 job arrives: it is served first; the P4 job gives tokens back, and its cap stays
        let before = cap_of(&s, "j1");
        start_job(b, &mut s, &out, "j2", forseti::Priority::P2);
        s.ready(b);
        s.ready(b);
        let (p1, p2) = (
            s.pool_jobs["j1"].parallelism(),
            s.pool_jobs["j2"].parallelism(),
        );
        assert!(
            p2 > p1,
            "the P2 job takes the spare tokens first: {p1} against {p2}"
        );
        assert!(p1 < alone, "the P4 job gave tokens back: {alone} then {p1}");
        // the cap follows the tokens down (their memory is the P2 job's room), and stays at their need
        assert!(
            cap_of(&s, "j1") < before,
            "the P4 job gave its cap back: {before} then {}",
            cap_of(&s, "j1")
        );
        for job in ["j1", "j2"] {
            assert!(cap_of(&s, job) >= need_of(&s, job), "{job}");
        }
        // a cap went down only after the tokens it carried were taken back from the fifo
        for (container, from, to, tokens) in &saman::lock(&calls).resizes {
            if to < from {
                assert!(
                    tokens.is_some_and(|t| t < 6),
                    "{container} was lowered with {tokens:?} tokens in its fifo"
                );
            }
        }
    })
    .unwrap();
}

/// [D] (runners batch 2 row, Task 10a: the pool did not survive a `serve` restart) A `serve` started again beside a
/// running job that takes part in the jobserver takes the job's pool over at its hello, without waiting for a new job that
/// takes part: it drains the fifo, writes its own tokens, and sizes them by the budget. A token the job returns later is
/// taken as the pool's and trimmed, so the pool never grows past its target when the job returns what it held.
#[test]
fn a_restarted_serve_takes_over_the_jobserver_pool_its_running_job_holds() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("root");
        let mut spec = super::super::tests_spec();
        spec.derived.jobserver = true;
        spec.mem_mib.max = forseti::ceiling::AUTO;
        let (s1, up) = {
            let (mut s, out, _, up) = serve(b, d.path());
            hello(b, &mut s);
            out.take();
            offer_and_start(b, &mut s, &out, &spec);
            s.ready(b);
            // a running attempt has no result yet
            eitri::fs::remove_file(b, attempts::dir(&root, "j1", 1).join(RESULT)).unwrap();
            out.take();
            (s, up)
        };
        // the job's own end of its fifo: it holds the fifo open, as a running cargo does
        let job = rustix::fs::open(
            fifo_of(d.path(), "j1"),
            rustix::fs::OFlags::RDWR | rustix::fs::OFlags::NONBLOCK,
            rustix::fs::Mode::empty(),
        )
        .unwrap();
        let free = || rustix::io::ioctl_fionread(&job).unwrap();
        let size = free();
        assert!(size >= 1, "the first serve sized its pool");
        // the job holds one token, and tokens beyond the pool's are in the fifo (returned by jobs of a `serve` before)
        assert_eq!(rustix::io::read(&job, &mut [0u8; 1]), Ok(1));
        for _ in 0..16 {
            assert_eq!(rustix::io::write(&job, b"+"), Ok(1));
        }
        let left = free();
        drop(s1);
        // the second `serve`, the job still running
        let (mut s, _out, _, _) = serve_up(
            b,
            d.path(),
            Profile::Dedicated,
            Shared::default(),
            None,
            None,
            up,
        );
        hello(b, &mut s);
        let sized = free();
        assert!(
            sized >= 1 && sized < left,
            "the hello made the pool again: {left} tokens left in the fifo, {sized} after it was drained and sized"
        );
        s.ready(b);
        assert_eq!(free(), sized, "the budget sizes it the same way again");
        // the job returns its token: the pool is over its target by it for one look, and at it after
        assert_eq!(rustix::io::write(&job, b"+"), Ok(1));
        s.ready(b);
        assert_eq!(free(), sized, "the pool never grows past its target");
    })
    .unwrap();
}

/// [D] (ipf12 F5) A job that waits for room counts in the sharing: the running job holds the memory of its raised cap
/// (7 tokens), the waiting job needs more than is free, so the running job gives tokens and cap back, and the waiting job
/// is admitted at its next offer. Two `build` jobs ran one after the other in the proof because the running one kept it.
#[test]
fn a_job_that_waits_for_room_makes_the_running_job_give_memory_back() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        saman::lock(&calls)
            .fifos
            .insert("j1".into(), fifo_of(d.path(), "j1"));
        start_job(b, &mut s, &out, "j1", forseti::Priority::P4);
        for n in [2, 6] {
            saman::lock(&calls).rustc = n;
            s.ready(b);
        }
        let held = cap_of(&s, "j1");
        let offer = |s: &mut Serve<Out>| {
            let mut spec = super::super::tests_spec();
            spec.mem_mib = forseti::Range {
                min: 11_000,
                max: forseti::ceiling::AUTO,
            };
            s.handle(
                b,
                Frame::Offer {
                    r: JobRef {
                        job: "w1".into(),
                        attempt: 1,
                        nonce: crate::proto::Nonce([2; 16]),
                    },
                    spec: Box::new(spec),
                    priority: forseti::Priority::P3,
                    expected: None,
                    input_key: String::new(),
                    grant_hint: None,
                    sizing: None,
                },
            );
            out.take()
        };
        let first = offer(&mut s);
        assert!(
            first.iter().any(|f| matches!(f, Frame::Refuse { .. })),
            "the machine has no room for it yet: {first:?}"
        );
        for _ in 0..3 {
            s.ready(b);
        }
        assert!(
            cap_of(&s, "j1") < held,
            "the running job gave memory back for the waiting one: {held} then {} (the room waits for {:?}; the offer was answered {first:?})",
            cap_of(&s, "j1"),
            s.room.waiting_needs_mib()
        );
        let second = offer(&mut s);
        assert!(
            second
                .iter()
                .any(|f| matches!(f, Frame::Admit { r, .. } if r.job == "w1")),
            "the waiting job is admitted: {second:?}"
        );
    })
    .unwrap();
}
