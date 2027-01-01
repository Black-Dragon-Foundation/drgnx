//! What only Linux shows of a run: its groups are read from `/proc`, and a death signal is tied to a thread.

use super::*;

/// A real run whose child ends in its window: the child's own files are read at its start, and the list of every process
/// is not.
#[test]
fn a_real_run_that_ends_in_its_window_reads_no_list_of_processes() {
    saman::entry(|b| {
        // the child leads its group: its pid is the group's id
        let out = run_supervised(b, sh("echo $$"), Duration::from_secs(600)).unwrap();
        let pgid: i32 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
        let read = saman::lock(&crate::progress::GROUPS_READ).clone();
        assert!(
            !read.contains(&pgid),
            "the list of processes was read: {read:?}"
        );
    })
    .unwrap();
}

// Linux only: PR_SET_PDEATHSIG (what bwrap's `--die-with-parent` sets) fires when the thread that started the
// child ends, and a runtime ends a thread of its pool that is idle.
#[cfg(target_os = "linux")]
#[test]
fn a_run_that_outlives_the_threads_of_the_pool_ends_by_itself() {
    let rt = saman::Executor::tuned(1, |b| {
        b.thread_keep_alive(Duration::from_millis(100));
    })
    .unwrap();
    let args = [
        "--pdeathsig",
        "KILL",
        "--",
        "/bin/sh",
        "-c",
        "sleep 1; echo alive",
    ];
    let spec = Spec {
        program: "/usr/bin/setpriv".into(),
        args: args.map(Into::into).to_vec(),
        ..sh("")
    };
    let out = rt
        .block_on(run_async(spec, Duration::from_secs(60)))
        .unwrap();
    assert!(out.status.success(), "{:?}", out.status);
    assert_eq!(out.stdout, b"alive\n");
}
