//! What the tests read of a running process (Linux: its files under `/proc`).

use std::path::PathBuf;

/// Where the descriptor FD of process PID points.
pub(crate) fn open_as(b: &saman::Blocking, pid: i32, fd: i32) -> PathBuf {
    eitri::fs::read_link(b, format!("/proc/{pid}/fd/{fd}")).unwrap()
}

/// Whether process PID is no more: it is gone, or only its exit status is left.
pub(crate) fn ended(b: &saman::Blocking, pid: i32) -> bool {
    let status = format!("/proc/{pid}/status");
    eitri::fs::read_sys_to_string(b, "/proc", &status)
        .map_or(true, |s| s.lines().any(|l| l.starts_with("State:\tZ")))
}

/// Each thread of process PID: its name and state.
pub(crate) fn threads(b: &saman::Blocking, pid: i32) -> Vec<String> {
    eitri::fs::read_dir(b, format!("/proc/{pid}/task"))
        .map(|tasks| {
            tasks
                .flatten()
                .filter_map(|t| eitri::fs::read(b, t.path().join("status")).ok())
                .map(|status| {
                    String::from_utf8_lossy(&status)
                        .lines()
                        .filter(|l| l.starts_with("Name:") || l.starts_with("State:"))
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The resident memory of this process, bytes.
pub(crate) fn resident(b: &saman::Blocking) -> u64 {
    let status = eitri::fs::read_sys_to_string(b, "/proc", "/proc/self/status").unwrap();
    let kib = status
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|l| l.split_whitespace().next())
        .and_then(|n| n.parse::<u64>().ok())
        .unwrap();
    kib * 1024
}

/// The pages that this thread took new from the system so far.
pub(crate) fn faults(b: &saman::Blocking) -> u64 {
    let stat = eitri::fs::read_sys_to_string(b, "/proc", "/proc/thread-self/stat").unwrap();
    // the name (field 2) may hold blanks: the fields are counted from its end; the count is field 10
    let (_, rest) = stat.rsplit_once(')').unwrap();
    rest.split_whitespace().nth(7).unwrap().parse().unwrap()
}
