//! A restarted hub's look at its jobs' processes (store batch 6d): jobs.db holds each job's [`Proc`], and the job store's
//! restart asks the kernel about it, never a table of this process (a new hub's table is empty). The job's folder is
//! asked only of a process that is gone: what it left ([`of_job`]). A process is the job's only with its recorded start time in this boot; any other process with its pid is
//! another's and is never signalled.

use super::phase::{Found, Job, Lost, Proc};

/// What a job's process that is gone left in the job's folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Left {
    /// Nothing that says how far it came.
    Nothing,
    /// Its own whole exit.
    Exit,
    /// The word to start never reached its wrapper: nothing of the job ran.
    NoGo,
}

/// What the kernel says of P: BOOT is this boot's id (none: it could not be read), START_OF the start time of a live,
/// non-zombie pid (none: no such process).
pub fn found(p: &Proc, boot: Option<&str>, start_of: &dyn Fn(i32) -> Option<u64>) -> Found {
    // a process of another boot is gone, whatever its pid names now; a row with no boot id is taken as one
    if p.boot_id.is_empty() || boot != Some(p.boot_id.as_str()) {
        return Found::Lost(Lost::Rebooted);
    }
    // its pid with its start time: its own process. Another start time is another process (never signalled); the group
    // id is the leader's pid, so a group whose leader is gone is gone with it
    if start_of(p.pid) == Some(p.start_time) {
        Found::Alive
    } else {
        Found::Lost(Lost::ProcessGone)
    }
}

/// What the kernel has of J's process, KERNEL asked about it: a job with no process here has none. LEFT says whether a
/// process that is gone left its own whole exit; it is asked after the kernel, for a process writes its exit before it
/// goes.
pub fn of_job(j: &Job, kernel: &dyn Fn(&Proc) -> Found, left: &dyn Fn(&Job) -> Left) -> Found {
    let Some(p) = &j.proc else {
        return Found::Lost(Lost::ProcessGone);
    };
    match kernel(p) {
        // not after a reboot, also with a whole exit: a power cut can keep the exit and lose files that the job wrote
        // before it. A pass whose files can be lost is a wrong pass, and a second run costs less
        said @ Found::Lost(Lost::ProcessGone) => match left(j) {
            Left::Exit => Found::Exited,
            Left::NoGo => Found::NotStarted,
            Left::Nothing => said,
        },
        said => said,
    }
}

/// The kernel's answer for a job's process, read on B: the boot id once, each start time from `/proc`.
pub fn kernel(b: &saman::Blocking) -> impl Fn(&Proc) -> Found + '_ {
    let boot = draugr::boot_id(b).ok();
    move |p| {
        found(p, boot.as_deref(), &|pid| {
            draugr::alive(pid)
                .then(|| draugr::start_time(b, pid).ok())
                .flatten()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc_in(boot: &str) -> Proc {
        Proc {
            pid: 4242,
            start_time: 77,
            pgid: 4242,
            boot_id: boot.into(),
            unit: None,
            relay: None,
            keyed: false,
            entity: None,
            at: 1.0,
        }
    }

    // [D] pure (store batch 6d, the manager's call 2026-12-21): the kernel decides a restarted job's process: its pid with
    // its start time in this boot is alive; another boot (or none recorded) is a reboot; no process, or its pid with
    // another start time (a reused pid), is gone
    #[test]
    fn the_kernel_decides_a_restarted_jobs_process() {
        let same = |pid: i32| (pid == 4242).then_some(77);
        let reused = |pid: i32| (pid == 4242).then_some(78);
        let none = |_: i32| None;
        let p = proc_in("boot-a");
        assert_eq!(found(&p, Some("boot-a"), &same), Found::Alive);
        assert_eq!(
            found(&p, Some("boot-b"), &same),
            Found::Lost(Lost::Rebooted),
            "another boot"
        );
        assert_eq!(
            found(&proc_in(""), Some("boot-a"), &same),
            Found::Lost(Lost::Rebooted),
            "a row with no boot id"
        );
        assert_eq!(
            found(&p, None, &same),
            Found::Lost(Lost::Rebooted),
            "this boot unknown: not this boot"
        );
        assert_eq!(
            found(&p, Some("boot-a"), &reused),
            Found::Lost(Lost::ProcessGone),
            "a reused pid"
        );
        assert_eq!(
            found(&p, Some("boot-a"), &none),
            Found::Lost(Lost::ProcessGone),
            "no process"
        );
    }

    // [D] pure: the exit that a process left counts only when the process is gone in this boot. After a reboot it does
    // not: a power cut can keep the exit and lose what the job wrote before it
    #[test]
    fn a_left_exit_counts_only_for_a_process_that_is_gone() {
        let mut j = super::super::testkit::job("q1", &[]);
        j.proc = Some(proc_in("boot-a"));
        let said = |kernel: Found, left: Left| of_job(&j, &|_| kernel, &|_| left);
        let gone = Found::Lost(Lost::ProcessGone);
        assert_eq!(said(gone, Left::Exit), Found::Exited);
        assert_eq!(said(gone, Left::NoGo), Found::NotStarted);
        assert_eq!(said(gone, Left::Nothing), gone);
        assert_eq!(said(Found::Alive, Left::Exit), Found::Alive);
        assert_eq!(said(Found::Alive, Left::NoGo), Found::Alive);
        let rebooted = Found::Lost(Lost::Rebooted);
        assert_eq!(said(rebooted, Left::Exit), rebooted);
        assert_eq!(said(rebooted, Left::NoGo), rebooted);
        j.proc = None;
        let exit = |_: &Job| Left::Exit;
        assert_eq!(of_job(&j, &|_| gone, &exit), gone, "it never ran here");
    }
}
