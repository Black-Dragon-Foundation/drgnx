//! The jobserver is one fifo per job, sized together from the one budget (`forseti::alloc::share`); a job's memory cap is a
//! fixed guard that the pool never raises or lowers.
//!
//! test-pattern: [D] `serve` driven by hand on the fake platform (8 cores, 32 GiB).

use super::*;
use jord::linux::jobserver::FIFO;

/// The fifo of JOB under the test's runner folder.
fn fifo_of(d: &Path, job: &str) -> PathBuf {
    d.join("root").join("jobserver").join(job).join(FIFO)
}

/// Offers JOB (a job that takes part) at PRIORITY and starts it.
pub(super) fn start_job(
    b: &saman::Blocking,
    s: &mut Serve<Out>,
    out: &Out,
    job: &str,
    priority: forseti::Priority,
) {
    start_measured(b, s, out, job, priority, None);
}

/// [`start_job`] of a job whose key has a measured parallelism of PAR.
fn start_measured(
    b: &saman::Blocking,
    s: &mut Serve<Out>,
    out: &Out,
    job: &str,
    priority: forseti::Priority,
    par: Option<u32>,
) {
    let mut spec = super::super::tests_spec();
    spec.derived.jobserver = true;
    // a stage writes no maximum: the machine's room is its ceiling
    spec.mem_mib.max = forseti::ceiling::AUTO;
    let r = JobRef {
        job: job.into(),
        attempt: 1,
        nonce: hofr::Nonce([1; 16]),
    };
    s.handle(
        b,
        Frame::Job {
            r: r.clone(),
            spec: Box::new(spec),
            priority,
            expected: None,
            input_key: String::new(),
            head: None,
            est: forseti::estimate::KeyEstimate {
                par_peak: par,
                ..crate::serve::warm_est(512)
            },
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
            image: Some(TESTS_IMAGE.into()),
            env: vec![],
            net_hosts: vec![],
            net: vec![],
            pins: vec![],
            parser: String::new(),
        },
    );
    out.take();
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

/// [D] (F2) A job given more tokens in the middle of a build, because another job arrived, gives tokens back: the job of
/// a higher priority is served first, and no cap moves (the caps are fixed guards).
#[test]
fn a_job_given_more_tokens_mid_build_serves_the_higher_priority_first() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        start_job(b, &mut s, &out, "j1", forseti::Priority::P4);
        for n in [2, 6] {
            saman::lock(&calls).rustc = n;
            s.ready(b);
            assert!(
                s.pool_jobs["j1"].parallelism() >= 2,
                "a lone job gets spare tokens"
            );
        }
        let alone = s.pool_jobs["j1"].parallelism();
        // a P2 job arrives: it is served first; the P4 job gives tokens back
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
    })
    .unwrap();
}

/// [D] (the allocator design, 5.3.4, approved by the user 2026-12-21) The fifos hold the controller's token total, not
/// `cores − Σ expected`: the total is the free cores (8 on this dedicated machine), and two windows of our own jobs' CPU
/// contention never halve it; a lone job's fifo follows it.
#[test]
fn the_fifos_follow_the_controller_total() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(std::time::Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        saman::lock(&calls).psi_trigger = true;
        hello(b, &mut s);
        s.ready(b);
        out.take();
        start_job(b, &mut s, &out, "j1", forseti::Priority::P3);
        for _ in 0..2 {
            clock.advance(std::time::Duration::from_secs(2));
            // 80 % of the window the work slice's tasks wait for a CPU: our own contention, no reason to cut the total
            saman::lock(&calls).read.cpu_some_work_us += 1_600_000;
            s.ready(b);
        }
        assert_eq!(s.pool_jobs["j1"].parallelism(), 8);
    })
    .unwrap();
}

/// [D] A lone build whose key was measured at one compiler gets every token of the machine (8). When a second job wants
/// tokens, the build keeps what its compilers hold and gives them back as they end: a token it returns goes, and is not
/// there for its next compiler.
#[test]
fn a_lone_build_holds_every_token_and_gives_them_back_as_its_compilers_end() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        start_measured(b, &mut s, &out, "j1", forseti::Priority::P4, Some(1));
        s.ready(b);
        assert_eq!(s.pool_jobs["j1"].parallelism(), 8, "alone");
        // the build's own end of its fifo, with a compiler on each of its 7 tokens
        let job = rustix::fs::open(
            fifo_of(d.path(), "j1"),
            rustix::fs::OFlags::RDWR | rustix::fs::OFlags::NONBLOCK,
            rustix::fs::Mode::empty(),
        )
        .unwrap();
        assert_eq!(rustix::io::read(&job, &mut [0u8; 7]), Ok(7));
        start_measured(b, &mut s, &out, "j2", forseti::Priority::P2, None);
        s.ready(b);
        assert_eq!(s.pool_jobs["j2"].parallelism(), 7, "the second job's share");
        for left in 0..7 {
            // a compiler ends: its token comes back, and the pool takes it
            assert_eq!(rustix::io::write(&job, b"+"), Ok(1));
            s.ready(b);
            assert_eq!(rustix::io::ioctl_fionread(&job), Ok(0), "compiler {left}");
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
            MachineRole::Dedicated,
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
