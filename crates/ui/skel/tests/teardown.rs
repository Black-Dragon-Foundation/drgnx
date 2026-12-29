//! T1 test of closing the shell after the display went: nothing it opened stays behind.  nextest runs each test in a
//! process of its own, so the process's descriptor and thread counts are this test's own.  The harness is
//! `common/mod.rs`.

use crate::common::*;
use skel::api::{ShellBackend, ShellError};
use std::time::Duration;
use stund::Instant;

fn fds(b: &saman::Blocking) -> usize {
    eitri::fs::read_dir(b, "/proc/self/fd").unwrap().count()
}

fn tasks(b: &saman::Blocking) -> usize {
    live_threads(b)
}

/// What the process holds resident, and its own memory in swap, in KiB: VmRSS alone loses what was swapped out, and
/// the drawn buffer is a shared mapping, which the process's own memory does not count.
fn rss_kib(b: &saman::Blocking) -> u64 {
    let status = eitri::read_string(
        b,
        std::path::Path::new(&format!("/proc/{}/status", std::process::id())),
        1 << 16,
    )
    .unwrap();
    let line = status.lines().find(|l| l.starts_with("VmRSS:")).unwrap();
    let rss: u64 = line.split_whitespace().nth(1).unwrap().parse().unwrap();
    rss + raun::memory::usage(b).unwrap().swap / 1024
}

/// One cycle: open, a mapped window (one presented buffer), the compositor drops every client (a restart in place, the
/// socket kept), `DISCONNECTED`, close.
fn cycle(b: &saman::Blocking, rec: &Recorder) {
    let mut shell = rec.open(b);
    // 470 KiB of drawn buffer: a kept mapping would show in VmRSS
    let w = mapped_window(&mut shell, 400, 300);
    let reply = rec.control(b, r#"{"cmd":"restart","mode":"keep-socket"}"#);
    assert!(reply.contains("\"ok\":true"), "{reply}");
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match shell.next_event() {
            Ok(Some(_)) => {}
            Ok(None) => {
                assert!(Instant::now() < deadline, "no DISCONNECTED");
                // the recorder closes a killed client's socket at its next dispatch of the clients, which a request
                // from any client starts
                let _outcome_not_needed = shell.set_title(w, "t");
                let _outcome_not_needed = shell.flush();
                readable_within(shell.wake_fd(), 50);
            }
            Err(e) => {
                assert_eq!(e, ShellError::Disconnected);
                break;
            }
        }
    }
    // the close ends the reader (a drop only asks it): the thread count is back to the baseline when it returns
    shell.close();
    drop(shell);
}

/// The plan names it `reader::…` (and `check.sh --test reader` selects it).
mod reader {
    use super::*;

    /// 50 cycles of open, window, present, the compositor going, close: the descriptors and threads come back to the
    /// baseline, and the resident set grows less than 2 MiB.
    #[test]
    fn close_joins_the_reader_and_frees() {
        saman::entry(|b| {
            let rec = Recorder::start(b, "sway");
            // the first cycles fill what lives as long as the process (libwayland's log handler, allocator arenas)
            for _ in 0..3 {
                cycle(b, &rec);
            }
            let (fd0, task0, rss0) = (fds(b), tasks(b), rss_kib(b));
            for _ in 0..50 {
                cycle(b, &rec);
            }
            let (fd1, task1, rss1) = (fds(b), tasks(b), rss_kib(b));
            assert_eq!(fd1, fd0, "descriptors");
            assert_eq!(task1, task0, "threads");
            assert!(
                rss1 < rss0 + 2048,
                "VmRSS grew {} KiB over 50 cycles",
                rss1.saturating_sub(rss0)
            );
            // the compositor saw every client go
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                let c = rec.control(b, r#"{"cmd":"connections"}"#);
                if number(&c, "live") == Some(0) {
                    break;
                }
                assert!(Instant::now() < deadline, "clients left: {c}");
                stund::sleep_blocking(Duration::from_millis(10));
            }
        })
        .unwrap();
    }
}
