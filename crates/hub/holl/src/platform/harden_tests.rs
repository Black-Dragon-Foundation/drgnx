//! The hardened process: no other process reads it, and the stall judge still knows the calls of its threads.

use crate::server::harden;

/// Whether this process has `CAP_SYS_PTRACE` (bit 19 of `CapEff`), which reads a non-dumpable process anyway.
fn has_cap_sys_ptrace(b: &saman::Blocking) -> bool {
    eitri::fs::read_to_string(b, "/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("CapEff:"))
                .and_then(|v| u64::from_str_radix(v.trim(), 16).ok())
        })
        .is_some_and(|caps| caps & (1 << 19) != 0)
}

/// `harden` runs in a forked child, which reports `PR_GET_DUMPABLE` over a pipe: this test binary stays dumpable
/// (review S6).  With `CAP_SYS_PTRACE` here, the child's view of itself is still checked; the parent's look at the
/// child's `/proc/PID/exe` (refused for a non-dumpable process) is skipped, with the reason.
#[test]
fn the_hub_is_not_dumpable() {
    saman::entry(|b| {
        use std::io::Read;
        use std::os::fd::FromRawFd;
        // opened here, so that `harden` in the child has none to open
        saman::stall::keep_kernel_files();
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: a two-int array, as pipe(2) takes
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: the child calls only async-signal-safe functions (prctl, write, pause) until it is killed
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed");
        if pid == 0 {
            annall::done(harden(), "harden"); // what it did is read back below
            // SAFETY: prctl(PR_GET_DUMPABLE) takes no pointer
            let d = unsafe { libc::prctl(libc::PR_GET_DUMPABLE) } as u8;
            // SAFETY: one byte from a live buffer to the pipe's write end
            unsafe { libc::write(fds[1], (&raw const d).cast(), 1) };
            // wait for the parent to look at us: it kills us after (reading the pipe would take back our own byte)
            loop {
                // SAFETY: pause(2) takes nothing and is async-signal-safe
                unsafe { libc::pause() };
            }
        }
        // the child is killed and reaped however the test ends, a failed assertion below included: a child left in
        // pause() would hold the test's output open, and the run would never end
        struct Reap(libc::pid_t);
        impl Drop for Reap {
            fn drop(&mut self) {
                // SAFETY: SIGKILL to our own child (blocked in pause), then waitpid on it
                unsafe {
                    libc::kill(self.0, libc::SIGKILL);
                    libc::waitpid(self.0, std::ptr::null_mut(), 0);
                }
            }
        }
        let child = Reap(pid);
        // SAFETY: the parent owns its copies of both ends
        let (mut r, w) = unsafe {
            (
                std::fs::File::from_raw_fd(fds[0]),
                std::fs::File::from_raw_fd(fds[1]),
            )
        };
        let mut d = [9u8; 1];
        r.read_exact(&mut d).unwrap();
        assert_eq!(d[0], 0, "the child is not dumpable after harden");
        if has_cap_sys_ptrace(b) {
            annall::err_line(
                "skipped: CAP_SYS_PTRACE is effective here, so /proc/PID/exe of a non-dumpable process reads",
            );
        } else {
            assert!(
                eitri::fs::read_link(b, format!("/proc/{pid}/exe")).is_err(),
                "another process reads the hub's /proc/PID/exe"
            );
        }
        drop((r, w));
        drop(child);
        // and this test binary is still dumpable
        // SAFETY: prctl(PR_GET_DUMPABLE) takes no pointer
        assert_eq!(unsafe { libc::prctl(libc::PR_GET_DUMPABLE) }, 1);
    })
    .unwrap();
}

/// The stall judge must know the call that a held worker is in, and a hardened process cannot open the kernel's file that
/// says it: `harden` opens it before. The text of the call has no address and none of its arguments.
#[test]
fn a_hardened_process_still_knows_the_call_a_thread_waits_in() {
    use saman::stall::{Syscall, call_words, pc_present, syscall_of};
    /// This test's process is dumpable again when it ends.
    struct Dumpable;
    impl Drop for Dumpable {
        fn drop(&mut self) {
            let again =
                rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::Dumpable);
            annall::done(again, "dumpable again");
        }
    }
    saman::entry(|b| {
        let (says, said) = std::sync::mpsc::channel();
        let (free, freed) = std::sync::mpsc::channel::<()>();
        let waiter = saman::spawn_thread("test-waits", move |b| {
            let tid = i64::from(rustix::thread::gettid().as_raw_nonzero().get());
            says.send(tid).unwrap();
            annall::done(saman::recv(b, &freed), "the test's end");
        })
        .unwrap();
        let tid = saman::recv(b, &said).unwrap();
        let _dumpable = Dumpable;
        harden().unwrap();
        if has_cap_sys_ptrace(b) {
            annall::err_line("CAP_SYS_PTRACE is effective here: the files can open anyway");
        } else {
            let late = eitri::fs::read_to_string(b, format!("/proc/self/task/{tid}/syscall"));
            assert!(late.is_err(), "the file opens in a hardened process");
        }
        assert!(syscall_of(tid).is_some(), "the call is not known");
        skuld::wait_until("the thread asleep in its call", 30, || {
            matches!(syscall_of(tid), Some(Syscall::In(_))).then_some(())
        });
        let words = call_words(tid);
        assert!(words.parse::<i64>().is_ok(), "more than the call: {words}");
        assert_eq!(pc_present(harden as *const () as usize as u64), Some(true));
        free.send(()).unwrap();
        saman::join(b, waiter).unwrap();
    })
    .unwrap();
}
