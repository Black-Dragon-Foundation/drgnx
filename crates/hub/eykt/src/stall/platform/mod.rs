//! What the watchdog asks of the system: the kernel's view of a held thread, its frames, and where the evidence of a
//! late time comes from.

pub(super) mod frames;
#[cfg(target_os = "macos")]
mod macos;

/// Whether the system gives the kernel's view of a thread ([`kernel`]) and its frames ([`frames::top`]): Linux.
pub(super) const HAS_KERNEL_VIEW: bool = cfg!(target_os = "linux");

/// The kernel's view of thread TID: its state, wait channel and system call (what a sync call waits in: the number and,
/// for a file call, the name; never its arguments), and the place of the `saman::lock` call it waits in
/// (`saman::stall::lock_wait`); Linux only. `ratatoskr debug stacks` reads every thread of the hub's through it.
pub fn kernel(b: &saman::Blocking, tid: i64) -> String {
    if !HAS_KERNEL_VIEW {
        return "no kernel view off Linux".into();
    }
    let read = |f: &str| {
        eitri::fs::read_to_string(b, format!("/proc/self/task/{tid}/{f}"))
            .map(|s| s.trim().to_owned())
            .unwrap_or_default()
    };
    let state = read("status")
        .lines()
        .find_map(|l| l.strip_prefix("State:").map(|s| s.trim().to_owned()))
        .unwrap_or_default();
    // the place that asked for the lock, and the time in its wait: a poll can be much older than the wait in it
    let lock = saman::stall::lock_wait(tid)
        .map(|w| {
            format!(
                ", waits {} ms for the lock asked for at {}:{}",
                w.since.elapsed().as_millis(),
                w.at.file(),
                w.at.line()
            )
        })
        .unwrap_or_default();
    format!(
        "state {state}, wchan {}, syscall {}{lock}",
        read("wchan"),
        saman::stall::call_words(tid)
    )
}

/// Where this system's evidence comes from is installed (Linux reads the kernel's files itself).
pub(super) fn install_evidence() {
    #[cfg(target_os = "macos")]
    saman::stall::evidence::install(Box::new(macos::Mac::new()));
}
