//! The orphan reaper (docs/develop/hub.md, "The orphan reaper"): at start, Ratatoskr kills the process groups a
//! crashed hub recorded in `runtime.db`, and only those.
//!
//! Every signal, the `0` probes included, goes through a [`Signaller`], so tests can watch what would be sent.

use std::io;
use std::time::Duration;

/// A `runtime.db` process row as read: any column may be NULL.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Record {
    pub pid: Option<i32>,
    pub start_time: Option<u64>,
    pub pgid: Option<i32>,
    pub boot_id: Option<String>,
}

/// Why a record was left alone without a look at its processes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    /// `pid`, `pgid`, `start_time` or `boot_id` is NULL.
    NoPid,
    /// The group is one nobody may kill: `pgid <= 1`, our own group or our session leader's, or the pid is ours.
    Refused,
    /// Recorded in another boot.
    OtherBoot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReapOutcome {
    /// The group was signalled and no longer exists.
    Killed,
    /// The recorded pid now belongs to another process (another start time): left alone.
    Reused,
    /// Neither the leader nor the group exists.
    Gone,
    Skipped(Skip),
    /// Signalling failed, or the group outlived SIGKILL by [`KILL_WAIT`].
    Failed(io::ErrorKind),
}

/// Sends signals: `kill(2)` semantics, a negative `target` names a process group.
pub trait Signaller: Sync {
    fn kill(&self, target: i32, sig: i32) -> io::Result<()>;

    /// The wait between two probes of a signalled group: on the installed clock (`stund`), so a test that
    /// watches signals decides when a grace has passed.  A signaller of real processes waits in real time.
    fn pause(
        &self,
        d: Duration,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(stund::sleep(d))
    }
}

/// `libc::kill`. It refuses `target` 0 and -1 (the caller's group and every process of the user) whatever its caller
/// asks.
pub struct RealSignaller;

impl Signaller for RealSignaller {
    /// Real processes exit in real time, whatever clock a test installed.
    fn pause(
        &self,
        d: Duration,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(stund::real::sleep(d))
    }

    fn kill(&self, target: i32, sig: i32) -> io::Result<()> {
        if target == 0 || target == -1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "kill(0) and kill(-1) are never sent",
            ));
        }
        // SAFETY: kill(2) has no memory effects.
        if unsafe { libc::kill(target, sig) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

/// SIGTERM to SIGKILL.
pub const GRACE: Duration = Duration::from_secs(2);
/// How long after SIGKILL the group may take to go before the reaper reports [`ReapOutcome::Failed`].
pub const KILL_WAIT: Duration = Duration::from_secs(5);
/// How often the reaper probes a group it signalled.
const POLL: Duration = Duration::from_millis(20);

/// Reap each record, in order (one outcome per record), by the rule in hub.md:
/// 1. a NULL `pid`, `pgid`, `start_time` or `boot_id` → `Skipped(NoPid)`, nothing signalled;
/// 2. a group nobody may kill ([`refused`]) or our own pid → `Skipped(Refused)`;
/// 3. another boot (or ours unknown) → `Skipped(OtherBoot)`;
/// 4. the leader alive, not a zombie, with the recorded start time → reap;
/// 5. the leader alive with another start time → `Reused` (a live group with that id is the new process's);
/// 6. the leader dead and the group alive → reap: POSIX does not reuse a group id while the group exists;
/// 7. otherwise `Gone`.
pub async fn reap(records: &[Record], sig: &dyn Signaller) -> Vec<ReapOutcome> {
    // `/proc` is read on saman's `FS` class, never on the caller's worker
    let boot = saman::blocking::FS
        .run("draugr-boot-id", crate::starttime::boot_id)
        .await
        .ok()
        .and_then(Result::ok);
    let mut out = Vec::with_capacity(records.len());
    for r in records {
        out.push(reap_one(r, boot.as_deref(), sig).await);
    }
    out
}

/// What the rule of [`reap`] decides for one record, before any signal.
enum Plan {
    /// Nothing to signal: this is the outcome.
    Done(ReapOutcome),
    /// The group PGID is the record's: signal it.
    Terminate(i32),
}

/// The rule of [`reap`], rules 1 to 7, up to the signal. LEADER gives the leader's status (`/proc`) when it is asked.
fn plan(
    r: &Record,
    boot: Option<&str>,
    sig: &dyn Signaller,
    leader: impl FnOnce(i32) -> io::Result<crate::starttime::Stat>,
) -> Plan {
    let (Some(pid), Some(start_time), Some(pgid), Some(rec_boot)) =
        (r.pid, r.start_time, r.pgid, r.boot_id.as_deref())
    else {
        return Plan::Done(ReapOutcome::Skipped(Skip::NoPid));
    };
    if refused(pgid) || pid <= 1 || pid == std::process::id() as i32 {
        return Plan::Done(ReapOutcome::Skipped(Skip::Refused));
    }
    if boot != Some(rec_boot) {
        return Plan::Done(ReapOutcome::Skipped(Skip::OtherBoot));
    }
    if probe(sig, pid) {
        match leader(pid) {
            Ok(s) if !s.zombie => {
                return if s.start_time == start_time {
                    Plan::Terminate(pgid)
                } else {
                    Plan::Done(ReapOutcome::Reused)
                };
            }
            // A zombie, or it exited after the probe: the leader is dead.
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            // Alive but unreadable: its start time cannot be checked, so nothing is signalled.
            Err(e) => return Plan::Done(ReapOutcome::Failed(e.kind())),
        }
    }
    if probe(sig, -pgid) {
        return Plan::Terminate(pgid);
    }
    Plan::Done(ReapOutcome::Gone)
}

async fn reap_one(r: &Record, boot: Option<&str>, sig: &dyn Signaller) -> ReapOutcome {
    // the leader's status is read first, on saman's `FS` class; the rule asks for it only when the leader answers
    let leader = match r.pid {
        Some(pid) => saman::blocking::FS
            .run("draugr-stat", move |b| crate::starttime::stat(b, pid))
            .await
            .unwrap_or_else(|e| Err(io::Error::other(e))),
        None => Err(io::ErrorKind::NotFound.into()),
    };
    match plan(r, boot, sig, |_| leader) {
        Plan::Done(outcome) => outcome,
        Plan::Terminate(pgid) => terminate(pgid, GRACE, sig).await,
    }
}

/// [`reap`] for a thread with no runtime (the hub's forced end), with the same rule. The groups are signalled together:
/// SIGTERM to each, [`GRACE`] for all of them, then SIGKILL to those left, and [`KILL_WAIT`] at most for all of them, so
/// the whole takes `GRACE + KILL_WAIT` at most, whatever the number of records. Waits for real.
pub fn reap_blocking(
    b: &saman::Blocking,
    records: &[Record],
    sig: &dyn Signaller,
) -> Vec<ReapOutcome> {
    let boot = crate::starttime::boot_id(b).ok();
    let mut out: Vec<Option<ReapOutcome>> = Vec::with_capacity(records.len());
    let mut groups: Vec<(usize, i32)> = Vec::new();
    for (i, r) in records.iter().enumerate() {
        match plan(r, boot.as_deref(), sig, |pid| {
            crate::starttime::stat(b, pid)
        }) {
            Plan::Done(o) => out.push(Some(o)),
            Plan::Terminate(pgid) => {
                out.push(None);
                match sig.kill(-pgid, libc::SIGTERM) {
                    Ok(()) => groups.push((i, pgid)),
                    Err(e) if e.raw_os_error() == Some(libc::ESRCH) => {
                        out[i] = Some(ReapOutcome::Gone);
                    }
                    Err(e) => out[i] = Some(ReapOutcome::Failed(e.kind())),
                }
            }
        }
    }
    let all: Vec<i32> = groups.iter().map(|&(_, pgid)| pgid).collect();
    wait_all_gone(b, sig, &all, GRACE);
    // the ones that went to SIGTERM alone were killed
    for &(i, pgid) in &groups {
        if !group_left(b, sig, pgid) {
            out[i] = Some(ReapOutcome::Killed);
        }
    }
    groups.retain(|&(i, _)| out[i].is_none());
    for &(i, pgid) in &groups {
        match sig.kill(-pgid, libc::SIGKILL) {
            Ok(()) => {}
            Err(e) if e.raw_os_error() == Some(libc::ESRCH) => out[i] = Some(ReapOutcome::Killed),
            Err(e) => out[i] = Some(ReapOutcome::Failed(e.kind())),
        }
    }
    let left: Vec<i32> = groups
        .iter()
        .filter(|(i, _)| out[*i].is_none())
        .map(|&(_, pgid)| pgid)
        .collect();
    let gone = wait_all_gone(b, sig, &left, KILL_WAIT);
    for &(i, _) in &groups {
        if out[i].is_none() {
            out[i] = Some(if gone {
                ReapOutcome::Killed
            } else {
                ReapOutcome::Failed(io::ErrorKind::TimedOut)
            });
        }
    }
    out.into_iter()
        .map(|o| o.unwrap_or(ReapOutcome::Gone))
        .collect()
}

/// Whether every group of PGIDS is gone within LIMIT (probes POLL apart, in real time).
fn wait_all_gone(b: &saman::Blocking, sig: &dyn Signaller, pgids: &[i32], limit: Duration) -> bool {
    let mut waited = Duration::ZERO;
    loop {
        if pgids.iter().all(|&g| !group_left(b, sig, g)) {
            return true;
        }
        if waited >= limit {
            return false;
        }
        stund::real::sleep_blocking(POLL);
        waited += POLL;
    }
}

/// SIGTERM to the group `-pgid`, SIGKILL after `grace`, then wait for it to go; with the refusals of [`reap`].
pub async fn kill_group(pgid: i32, grace: Duration, sig: &dyn Signaller) -> ReapOutcome {
    if refused(pgid) {
        return ReapOutcome::Skipped(Skip::Refused);
    }
    terminate(pgid, grace, sig).await
}

/// Groups nobody may signal: `pgid <= 1` (`kill(-1)` reaches every process of the user, `kill(0)` our own group),
/// our own group, and our session leader's (for example the terminal's shell).
fn refused(pgid: i32) -> bool {
    // SAFETY: getpgrp and getsid have no memory effects.
    pgid <= 1 || pgid == unsafe { libc::getpgrp() } || pgid == unsafe { libc::getsid(0) }
}

/// Whether the process `pid` exists (a zombie counts): `kill(pid, 0)` succeeds or fails with EPERM.  A `pid` below
/// 1 names a group or every process, never one process: false, nothing sent.
pub fn alive(pid: i32) -> bool {
    pid > 0 && probe(&RealSignaller, pid)
}

/// Whether `target` exists: `kill(target, 0)` succeeds or fails with EPERM (it exists, but is not ours to signal).
fn probe(sig: &dyn Signaller, target: i32) -> bool {
    match sig.kill(target, 0) {
        Ok(()) => true,
        Err(e) => e.raw_os_error() == Some(libc::EPERM),
    }
}

/// Whether the group can still be signalled; only ESRCH says it is gone. A group that only unreaped zombies are left
/// in (a leader nobody has waited for) answers `kill(-pgid, 0)` too, but nothing in it can run or be killed: it is
/// gone, where `/proc` shows it (GL-T12-5).
fn group_left(b: &saman::Blocking, sig: &dyn Signaller, pgid: i32) -> bool {
    match sig.kill(-pgid, 0) {
        Ok(()) => !only_zombies(b, pgid),
        Err(e) => e.raw_os_error() != Some(libc::ESRCH),
    }
}

/// [`group_left`] for an async caller: the signal is sent here, the read of `/proc` runs on saman's `FS` class. A class
/// that cannot run it counts as a `/proc` that cannot be read (the group is waited for).
async fn group_left_async(sig: &dyn Signaller, pgid: i32) -> bool {
    match sig.kill(-pgid, 0) {
        Ok(()) => !saman::blocking::FS
            .run("draugr-only-zombies", move |b| only_zombies(b, pgid))
            .await
            .unwrap_or(false),
        Err(e) => e.raw_os_error() != Some(libc::ESRCH),
    }
}

/// Whether the leader of group `pgid` is an unreaped zombie and every other process of the group is a zombie too, read
/// from `/proc`: `false` when `/proc` cannot be read, and on any other OS (the group is then waited for as before).
#[cfg(target_os = "linux")]
fn only_zombies(b: &saman::Blocking, pgid: i32) -> bool {
    // only a leader that is itself an unreaped zombie: a group whose members were killed and wait for init to reap them
    // is still going (its leader is gone), and is waited for as before
    let leader_is_zombie = eitri::read_string(
        b,
        std::path::Path::new(&format!("/proc/{pgid}/stat")),
        1 << 16,
    )
    .ok()
    .and_then(|s| {
        s.rsplit_once(')')
            .map(|(_, r)| r.trim_start().starts_with('Z'))
    })
    .unwrap_or(false);
    if !leader_is_zombie {
        return false;
    }
    let Ok(dir) = eitri::fs::read_dir(b, "/proc") else {
        return false;
    };
    for entry in dir.flatten() {
        if !entry
            .file_name()
            .to_string_lossy()
            .bytes()
            .all(|b| b.is_ascii_digit())
        {
            continue;
        }
        // "PID (comm) STATE PPID PGRP ...": comm may hold spaces and parentheses, so cut at the last `)`
        let Ok(stat) = eitri::read_string(b, &entry.path().join("stat"), 1 << 16) else {
            continue; // gone since the listing
        };
        let Some(rest) = stat.rsplit_once(')').map(|(_, r)| r) else {
            return false;
        };
        let mut f = rest.split_whitespace();
        let (state, _ppid, group) = (f.next(), f.next(), f.next());
        if group.and_then(|g| g.parse::<i32>().ok()) == Some(pgid)
            && !matches!(state, Some("Z" | "X"))
        {
            return false;
        }
    }
    true
}

#[cfg(not(target_os = "linux"))]
fn only_zombies(_b: &saman::Blocking, _pgid: i32) -> bool {
    false
}

async fn terminate(pgid: i32, grace: Duration, sig: &dyn Signaller) -> ReapOutcome {
    match sig.kill(-pgid, libc::SIGTERM) {
        Ok(()) => {}
        Err(e) if e.raw_os_error() == Some(libc::ESRCH) => return ReapOutcome::Gone,
        Err(e) => return ReapOutcome::Failed(e.kind()),
    }
    if wait_gone(sig, pgid, grace).await {
        return ReapOutcome::Killed;
    }
    match sig.kill(-pgid, libc::SIGKILL) {
        Ok(()) => {}
        Err(e) if e.raw_os_error() == Some(libc::ESRCH) => return ReapOutcome::Killed,
        Err(e) => return ReapOutcome::Failed(e.kind()),
    }
    if wait_gone(sig, pgid, KILL_WAIT).await {
        ReapOutcome::Killed
    } else {
        ReapOutcome::Failed(io::ErrorKind::TimedOut)
    }
}

/// Probe the group until it is gone (true) or `limit` has passed (false).  The wait is counted in probes (POLL each on
/// the installed clock), so a virtual clock decides when the limit is reached.
async fn wait_gone(sig: &dyn Signaller, pgid: i32, limit: Duration) -> bool {
    let mut waited = Duration::ZERO;
    loop {
        if !group_left_async(sig, pgid).await {
            return true;
        }
        if waited >= limit {
            return false;
        }
        sig.pause(POLL).await;
        waited += POLL;
    }
}
