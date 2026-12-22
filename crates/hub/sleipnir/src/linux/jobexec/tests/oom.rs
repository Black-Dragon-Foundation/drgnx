//! The verdict of a kill follows `memory.events` and nothing else (the allocator design, 5.3.7): the job's own `oom`, the
//! job's `oom_kill`, the work slice's `oom`. A peak that reached the cap, or a 137, is no word of an OOM.
//!
//! test-pattern: pure (D): `judge_run` over a `Seen` and fixture cgroup figures; no process, no cgroup.

use super::*;

const MIB: u64 = 1024 * 1024;

/// What `judge_run` says of SEEN, with AFTER as the job slice at the end and a grant cap of 4167 MiB.
fn judged(seen: &Seen, after: &CgroupStat) -> crate::linux::result::ResultJson {
    let mut r = None;
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("a3f.1.log");
        eitri::replace_file(b, std::path::Path::new(&log), "Checking foo\n".as_bytes()).unwrap();
        let mut s = spec(&log);
        s.grant.mem_cap_mib = 4167;
        r = Some(judge_run(
            b,
            d.path(),
            &s,
            seen,
            &CgroupStat::default(),
            after,
            Duration::from_secs(1),
        ));
    })
    .unwrap();
    r.unwrap()
}

/// [D] (audit F3, proof run 10i) A SIGKILL in a slice that reached its limit, with no `oom_kill` counted and no `oom`:
/// somebody else killed it. The verdict is no `oom`; it names the killer.
#[test]
fn a_sigkill_with_no_oom_kill_is_no_oom() {
    let seen = Seen {
        exit_code: Some(137),
        mem_peak: 2052 * MIB,
        killer: Some("podman kill of bld-run-4f2a".into()),
        ..Default::default()
    };
    let at_cap = CgroupStat {
        limit: 4167 * MIB,
        peak: 4167 * MIB,
        ..CgroupStat::default()
    };
    let r = judged(&seen, &at_cap);
    assert_eq!(
        r.verdict,
        Verdict::Infra("killed from outside: podman kill of bld-run-4f2a".into())
    );
    assert_eq!(
        r.mem_peak_mib, 2052,
        "the peak is what was seen, not the cap"
    );
}

/// [D] (audit F3) The page cache took the slice to its limit, and the job did not stop: `memory.peak` over `memory.max`
/// says nothing. The verdict is `pass`, and the row's peak is the need peak.
#[test]
fn a_peak_over_the_cap_is_no_oom() {
    let seen = Seen {
        exit_code: Some(0),
        mem_peak: 300 * MIB,
        ..Default::default()
    };
    let after = CgroupStat {
        limit: 1000 * MIB,
        peak: 2000 * MIB,
        anon: 100 * MIB,
        ..CgroupStat::default()
    };
    let r = judged(&seen, &after);
    assert_eq!(r.verdict, Verdict::Pass);
    assert_eq!(r.mem_peak_mib, 300);
}

/// [D] (audit F6) A job that hit its own limit: the row's peak is the cap that was live at the end (`memory.max` read
/// then, 6144 MiB), not the grant's 4167 MiB that the pool raised it from.
#[test]
fn an_oom_row_has_the_live_cap() {
    let seen = Seen {
        exit_code: Some(137),
        mem_peak: 2052 * MIB,
        oom: true,
        oom_kill: true,
        ..Default::default()
    };
    let after = CgroupStat {
        limit: 6144 * MIB,
        ..CgroupStat::default()
    };
    let r = judged(&seen, &after);
    assert_eq!(r.verdict, Verdict::Oom);
    assert_eq!(r.mem_peak_mib, 6144);
}

/// [D] The kernel ended the job in a crowd's stop: the job's `oom_kill` grew, its own `oom` did not, the work slice's
/// `oom` did. The verdict is `contention-oom`, and its peak is the need peak, never a cap.
#[test]
fn a_contention_oom_is_no_censored_row() {
    let seen = Seen {
        exit_code: Some(137),
        mem_peak: 900 * MIB,
        oom_kill: true,
        work_oom: true,
        ..Default::default()
    };
    let after = CgroupStat {
        limit: 6144 * MIB,
        ..CgroupStat::default()
    };
    let r = judged(&seen, &after);
    assert_eq!(r.verdict, Verdict::ContentionOom);
    assert_eq!(
        r.mem_peak_mib, 900,
        "no cap is the peak of a contention oom"
    );
}

/// [D] The result says what the job wrote apart from what it read, each rounded up to a MiB.
#[test]
fn the_result_says_what_the_job_wrote() {
    let after = CgroupStat {
        io: crate::linux::probe::IoBytes {
            read: 10 * MIB,
            written: 3 * MIB + 1,
        },
        ..CgroupStat::default()
    };
    let r = judged(&Seen::default(), &after);
    assert_eq!((r.io_mib, r.written_mib), (14, 4));
}
