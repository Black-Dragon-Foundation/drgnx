//! What the harness reads of its own process: its mappings, its threads, its descriptors and its status.

/// The folder with one entry for each open descriptor of this process.
pub const SELF_FD: &str = "/proc/self/fd";

/// The kernel's mark on a task that has begun to exit (`PF_EXITING`, include/linux/sched.h).
const PF_EXITING: u64 = 0x4;

/// How many window and layer buffers this process has mapped (the names of their memfds).
pub fn mapped_buffers(b: &saman::Blocking) -> usize {
    let maps = eitri::fs::read_sys_to_string(b, "/proc", "/proc/self/maps").unwrap();
    maps.lines()
        .filter(|l| l.contains("memfd:nhshell-buffer"))
        .count()
}

/// The process's threads that still run.  A joined thread is not among them, though its entry in `/proc/self/task`
/// outlives the join for a moment: the kernel wakes the joiner from the thread's exit (clearing its tid) before it
/// reaps it, and marks it exiting before that.
pub fn live_threads(b: &saman::Blocking) -> usize {
    eitri::fs::read_dir(b, "/proc/self/task")
        .unwrap()
        .filter_map(|e| eitri::read_string(b, &e.ok()?.path().join("stat"), 1 << 16).ok())
        .filter(|stat| {
            // after the name's ")": state, ppid, pgrp, session, tty_nr, tpgid, flags
            let flags = stat
                .rsplit_once(") ")
                .and_then(|(_, rest)| rest.split(' ').nth(6))
                .and_then(|f| f.parse::<u64>().ok());
            flags.is_some_and(|f| f & PF_EXITING == 0)
        })
        .count()
}

/// The kernel's status text of this process.
pub fn own_status(b: &saman::Blocking) -> String {
    eitri::read_string(
        b,
        std::path::Path::new(&format!("/proc/{}/status", std::process::id())),
        1 << 16,
    )
    .unwrap()
}
