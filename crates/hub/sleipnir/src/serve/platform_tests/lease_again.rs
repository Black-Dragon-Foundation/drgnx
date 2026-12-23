//! The pool folders of a running attempt across a restart of `serve`.
//!
//! test-pattern: [D] `serve` driven by hand over the fake platform; the lock that the test takes stands for job-exec's.

use super::*;
use crate::sync::outputs::hold_for_job;
use crate::sync::register::Register;

/// [D] (a runner that was installed while jobs ran: the layer of a job that passed was closed as not good, so its build was lost) A `serve`
/// that starts again beside a running job holds the job's output folder again, and the job's pass records in the folder what
/// it was built from: the next job at that tree starts warm.
#[test]
fn a_pass_after_a_serve_restart_keeps_its_output_folder_as_built() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("root");
        let dir = attempts::dir(&root, "j1", 1);
        let k = ("j1".to_string(), 1);
        let up = {
            let (mut s, out, _, up) = serve(b, d.path());
            hello(b, &mut s);
            out.take();
            offer_and_start(b, &mut s, &out, &spec_with_target());
            assert_eq!(s.live[&k].pool.as_ref().map(|p| p.leases.len()), Some(1));
            // a running attempt has no result yet
            eitri::fs::remove_file(b, dir.join(RESULT)).unwrap();
            up
        };
        let job = hold_for_job(b, &dir).unwrap();
        let (mut s, out, _, up) = serve_up(
            b,
            d.path(),
            MachineRole::Dedicated,
            Shared::default(),
            None,
            None,
            up,
        );
        hello(b, &mut s);
        out.take();
        let lent = s.live[&k].pool.as_ref().expect("the lease is taken up");
        let (id, path) = (lent.leases[0].id.clone(), lent.leases[0].path.clone());
        eitri::fs::write(b, path.join("built"), b"1").unwrap();
        drop(job);
        // the hub reads the attempt's log on: an attempt sends its end only then
        s.handle(
            b,
            Frame::Attach {
                r: jr(),
                log_offset: 0,
            },
        );
        ended_lend(b, &mut s, &out, &up, &dir);
        let rec = Register::open(b, &root).unwrap().folder(&id).unwrap();
        assert!(rec.content.source().is_some(), "{rec:?}");
    })
    .unwrap();
}
