//! One hub per data dir (design 3.2; review I2, I3): an exclusive `flock` on `hub-HASH.sock.lock`, held for the hub's
//! life (the kernel drops it when the process ends, so a crashed hub leaves no stale lock), with `"PID START_TIME\n"`
//! inside for display.  A hub that has stopped serving and only writes its store's queue before it ends marks the file
//! `"PID START_TIME stopping\n"` ([`Lock::mark_stopping`]): `stop` is answered by that mark, and `ensure` waits for the
//! release before it starts a hub, so two hubs never write the same store.
//!
//! A Lisp hub from before Ratatoskr locks the same path as a *directory* holding `pid` (`drgnx-hub--take-lock`).
//! While that pid is alive and its command line names `drgnx-hub-main`, the directory is respected, whether or not
//! the Lisp hub answers a ping: one too busy to answer is exactly what its lock is for.  A directory whose `pid` does
//! not read is a Lisp hub between its `mkdir` and its pid write while it is younger than [`LISP_LOCK_GRACE`].
//! Anything else (the pid gone, another program, an unreadable pid in an older directory) is taken over.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long a Lisp lock directory without a readable pid counts as one being made.
pub const LISP_LOCK_GRACE: Duration = Duration::from_secs(10);

/// What `serve` says (and exits 3 with) while a Lisp hub holds the lock.
pub const LISP_HUB_SERVES: &str = "a Lisp hub from before Ratatoskr serves here: drgnx hub stop";

/// The lock, held until dropped.
pub struct Lock {
    _file: File,
    pub path: PathBuf,
}

/// The third word of a stopping hub's lock file.
const STOPPING: &str = "stopping";

impl Lock {
    /// The hub serves no more and only finishes its store before it ends: the file says so (the lock stays held).  The
    /// text only grows, written over the old in place, so a reader sees the old text or the new, never an empty file.
    pub fn mark_stopping(&self) -> io::Result<()> {
        use std::os::unix::fs::FileExt;
        let mut buf = [0u8; 64];
        let n = self._file.read_at(&mut buf, 0)?;
        let line = format!(
            "{} {STOPPING}\n",
            String::from_utf8_lossy(&buf[..n]).trim_end()
        );
        self._file.write_all_at(line.as_bytes(), 0)
    }

    /// The open lock file once more, for a child that goes on holding the lock ([`inherited`]): a copy of the descriptor
    /// shares the open file, so the `flock` is one lock, held until this [`Lock`] drops.
    pub fn share(&self) -> io::Result<std::os::fd::OwnedFd> {
        Ok(self._file.try_clone()?.into())
    }
}

/// The lock the parent of this process holds for it, as descriptor FD (a [`Lock::share`] given to the child): FD must be
/// the open file at PATH, and a process must hold its `flock`. Else the reason. The descriptor is only closed when it is
/// dropped, never unlocked: the lock stays the parent's.
pub fn inherited(
    b2: &saman::Blocking,
    path: &Path,
    fd: i32,
) -> villa::Result<std::os::fd::OwnedFd> {
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::os::unix::fs::MetadataExt;
    // SAFETY: FD is a number the parent said it passed; it is checked to be open before it is owned, and nothing else in
    // this process owns it (the caller reads the number once, from its arguments).
    let owned = unsafe {
        if rustix::io::fcntl_getfd(std::os::fd::BorrowedFd::borrow_raw(fd)).is_err() {
            return Err(villa::Error::invalid(format!(
                "descriptor {fd} is not open"
            )));
        }
        OwnedFd::from_raw_fd(fd)
    };
    let held = File::from(owned);
    let (here, there) = match (held.metadata(), eitri::fs::metadata(b2, path)) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => {
            return Err(villa::Error::io(format!(
                "the lock file cannot be read: {e}"
            )));
        }
    };
    if (here.dev(), here.ino()) != (there.dev(), there.ino()) {
        return Err(villa::Error::invalid(format!(
            "descriptor {fd} is not the hub's lock file"
        )));
    }
    match holder(b2, path, &System) {
        Ok(Holder::Ratatoskr { .. }) => {}
        Ok(_) => return Err(villa::Error::invalid("nothing holds the hub's lock")),
        Err(e) => {
            return Err(villa::Error::io(format!(
                "cannot tell who holds the hub's lock: {e}"
            )));
        }
    }
    // the lock is held, and by this open file: asking for it again on the same open file changes nothing, and another
    // open file's hold refuses
    match rustix::fs::flock(&held, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(held.into()),
        Err(rustix::io::Errno::WOULDBLOCK) => Err(villa::Error::invalid(format!(
            "descriptor {fd} does not hold the hub's lock"
        ))),
        Err(e) => Err(villa::Error::io(format!(
            "cannot ask the lock of descriptor {fd}: {e}"
        ))),
    }
}

/// Dropping unlocks before the descriptor closes: a child another thread forked shares the open file until its exec,
/// and closing only our descriptor would leave the `flock` held through that copy.  `LOCK_UN` on any descriptor of the
/// open file releases it for all.
impl Drop for Lock {
    fn drop(&mut self) {
        annall::done(
            rustix::fs::flock(&self._file, rustix::fs::FlockOperation::Unlock),
            "rustix::fs::flock",
        );
    }
}

#[derive(Debug)]
pub enum LockError {
    /// A Lisp hub holds its lock directory here (exit 3).
    LispHub { pid: Option<u32> },
    /// Another Ratatoskr holds the lock (exit 3).
    Held,
    /// The lock cannot be taken for another reason (exit 1).
    Io(io::Error),
}

/// What the lock needs to know about other processes; the tests give their own.
pub trait Procs {
    /// `kill(pid, 0)` succeeds or fails with EPERM.
    fn alive(&self, pid: u32) -> bool;
    /// The process's command line has the argument `drgnx-hub-main`.
    fn is_lisp_hub(&self, b: &saman::Blocking, pid: u32) -> bool;
}

/// The real processes.
pub struct System;

impl Procs for System {
    fn alive(&self, pid: u32) -> bool {
        alive(pid)
    }

    fn is_lisp_hub(&self, b: &saman::Blocking, pid: u32) -> bool {
        command_line(b, pid).is_some_and(|args| args.iter().any(|a| a == b"drgnx-hub-main"))
    }
}

/// Set (to `1`) by a hub that re-executes itself for a restart, so the new image retries the lock it finds held.
pub const RESTARTED: &str = "RATATOSKR_RESTARTED";

/// What to do with a Lisp hub's lock directory.
#[derive(Debug, PartialEq, Eq)]
pub enum LispLock {
    Respect,
    TakeOver,
}

/// The decision on a Lisp lock directory whose `pid` file read as PID (none when it does not read) and whose age is
/// AGE.
pub fn judge_lisp_lock(
    b: &saman::Blocking,
    pid: Option<u32>,
    age: Duration,
    procs: &impl Procs,
) -> LispLock {
    match pid {
        // a live Lisp hub, answering or not
        Some(pid) if procs.alive(pid) && procs.is_lisp_hub(b, pid) => LispLock::Respect,
        Some(_) => LispLock::TakeOver,
        // between the Lisp hub's mkdir and its pid write
        None if age < LISP_LOCK_GRACE => LispLock::Respect,
        None => LispLock::TakeOver,
    }
}

/// [`acquire`], trying again up to TRIES times (calling PAUSE before each) while another process holds the lock: a hub
/// started by a restart (`RATATOSKR_RESTARTED`) waits for the lock its predecessor let go of with its exec.  Any other
/// answer comes at once.
pub fn acquire_retrying(
    b: &saman::Blocking,
    path: &Path,
    procs: &impl Procs,
    tries: u32,
    mut pause: impl FnMut(),
) -> Result<Lock, LockError> {
    let mut left = tries;
    loop {
        match acquire(b, path, procs) {
            Err(LockError::Held) if left > 0 => {
                left -= 1;
                pause();
            }
            other => return other,
        }
    }
}

/// Take the lock at PATH (`hub-HASH.sock.lock`), first judging a Lisp hub's lock directory there.
pub fn acquire(b: &saman::Blocking, path: &Path, procs: &impl Procs) -> Result<Lock, LockError> {
    if let Ok(meta) = eitri::fs::symlink_metadata(b, path)
        && meta.is_dir()
    {
        let pid = read_pid(b, &path.join("pid"));
        // a directory whose time is ahead of the clock counts as new: never take a lock over on a guess
        let age = meta
            .modified()
            .ok()
            .and_then(|t| eykt::clock::wall().duration_since(t).ok())
            .unwrap_or(Duration::ZERO);
        match judge_lisp_lock(b, pid, age, procs) {
            LispLock::Respect => return Err(LockError::LispHub { pid }),
            LispLock::TakeOver => {
                match eitri::fs::remove_dir_all(b, path) {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(LockError::Io(e)),
                    _ => {}
                }
                tracing::warn!(
                    pid,
                    "took over a stale Lisp hub's lock directory {}",
                    path.display()
                );
            }
        }
    }
    let mut file = eitri::open_lock(b, path, 0o600).map_err(|e| match e {
        // a Lisp hub made its directory since the check above
        eitri::FsError::NotRegular => LockError::LispHub { pid: None },
        e => LockError::Io(e.into()),
    })?;
    match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => {}
        Err(rustix::io::Errno::WOULDBLOCK) => return Err(LockError::Held),
        Err(e) => return Err(LockError::Io(e.into())),
    }
    let me = std::process::id();
    let started = i32::try_from(me)
        .ok()
        .and_then(|p| draugr::start_time(b, p).ok())
        .unwrap_or(0);
    file.set_len(0)
        .and_then(|()| file.write_all(format!("{me} {started}\n").as_bytes()))
        .map_err(LockError::Io)?;
    Ok(Lock {
        _file: file,
        path: path.to_path_buf(),
    })
}

/// What holds the lock at a path, seen from another process (`ensure`, `stop`).
#[derive(Debug, PartialEq, Eq)]
pub enum Holder {
    /// Nothing: no file, a file nobody holds, or a stale Lisp lock directory.
    Nobody,
    /// A Ratatoskr holds the `flock`; the file says `"PID START_TIME"` (none where it does not read), and STOPPING when
    /// it has stopped serving and finishes its store ([`Lock::mark_stopping`]).
    Ratatoskr {
        pid: Option<u32>,
        start: Option<u64>,
        stopping: bool,
    },
    /// A Lisp hub's lock directory that [`judge_lisp_lock`] respects (its pid, when it reads).
    Lisp { pid: Option<u32> },
}

/// The Lisp lock directory at PATH, as [`acquire`] would judge it: its pid and whether it is respected.  None when
/// PATH is not a directory.
pub fn lisp_dir(
    b: &saman::Blocking,
    path: &Path,
    procs: &impl Procs,
) -> Option<(Option<u32>, LispLock)> {
    let meta = eitri::fs::symlink_metadata(b, path)
        .ok()
        .filter(|m| m.is_dir())?;
    let pid = read_pid(b, &path.join("pid"));
    let age = meta
        .modified()
        .ok()
        .and_then(|t| eykt::clock::wall().duration_since(t).ok())
        .unwrap_or(Duration::ZERO);
    Some((pid, judge_lisp_lock(b, pid, age, procs)))
}

/// Who holds the lock at PATH.  Its directory must pass [`runstav::paths::trusted_dir`] first (refused: an error; not
/// there: nobody), and the file is read through it, never through a link, and only when it is this user's.  A
/// Ratatoskr's file is probed with `flock(LOCK_EX|LOCK_NB)`: it succeeding means nobody holds it (released again at
/// by an explicit unlock), so a stale file naming a live pid is no holder at all.
pub fn holder(b: &saman::Blocking, path: &Path, procs: &impl Procs) -> io::Result<Holder> {
    let dir = match runstav::paths::trusted_dir(b, path.parent().unwrap_or(Path::new("/"))) {
        Ok(d) => d,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Holder::Nobody),
        Err(e) => return Err(e),
    };
    if let Some((pid, verdict)) = lisp_dir(b, path, procs) {
        return Ok(match verdict {
            LispLock::Respect => Holder::Lisp { pid },
            LispLock::TakeOver => Holder::Nobody,
        });
    }
    let name = Path::new(path.file_name().unwrap_or_default());
    let mut file = match runstav::paths::open_in_trusted(b, &dir, name) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Holder::Nobody),
        Err(e) => return Err(e),
    };
    match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => {
            // released by name, not by the close: a child forked meanwhile shares this open file (see `Lock`'s drop)
            annall::done(
                rustix::fs::flock(&file, rustix::fs::FlockOperation::Unlock),
                "rustix::fs::flock",
            );
            return Ok(Holder::Nobody);
        }
        Err(rustix::io::Errno::WOULDBLOCK) => {}
        Err(e) => return Err(e.into()),
    }
    let mut text = String::new();
    annall::done((&mut file).take(64).read_to_string(&mut text), "lock");
    let mut fields = text.split_whitespace();
    let pid = fields
        .next()
        .and_then(|p| p.parse().ok())
        .filter(|p| *p > 0);
    let start = fields.next().and_then(|s| s.parse().ok());
    let stopping = fields.next() == Some(STOPPING);
    Ok(Holder::Ratatoskr {
        pid,
        start,
        stopping,
    })
}

/// The pid `stop` may signal for a held lock that names LOCK_PID and LOCK_START (call 14): only the process LISTENER
/// found listening on the hub's socket ([`stofn::peer::listener_of`]), when it is the lock's pid and its start time now
/// (START_TIME_OF; none: gone) is the recorded one, and its pidfd still names a running process (so the start time read
/// was its).  Anything else names both pids and refuses: a lock's text is never enough to signal what it names.
pub fn signal_target(
    lock_pid: Option<u32>,
    lock_start: Option<u64>,
    listener: &stofn::peer::Listener,
    start_time_of: impl Fn(u32) -> Option<u64>,
) -> villa::Result<u32> {
    let (Some(pid), Some(start)) = (lock_pid, lock_start) else {
        return Err(villa::Error::invalid(
            "the lock is held but does not name a process",
        ));
    };
    if listener.pid != pid {
        return Err(villa::Error::invalid(format!(
            "the process listening on its socket is pid {}, but the lock names pid {pid}: not signalling either",
            listener.pid
        )));
    }
    match start_time_of(pid) {
        Some(now) if now == start => {}
        Some(now) => {
            return Err(villa::Error::invalid(format!(
                "the lock names pid {pid} started at {start}, but that pid started at {now} (another process): not signalling it"
            )));
        }
        None => {
            return Err(villa::Error::invalid(format!(
                "the lock names pid {pid}, which is gone"
            )));
        }
    }
    if !listener.running() {
        return Err(villa::Error::invalid(format!("pid {pid} ended meanwhile")));
    }
    Ok(pid)
}

/// The pid in a Lisp lock directory's `pid` file (at most 32 bytes; anything but a number is none).
fn read_pid(b: &saman::Blocking, file: &Path) -> Option<u32> {
    let mut text = String::new();
    eitri::fs::open(b, file)
        .ok()?
        .take(32)
        .read_to_string(&mut text)
        .ok()?;
    text.trim().parse().ok().filter(|p| *p > 0)
}

/// Is PID a process ([`draugr::alive`]; a number above `i32::MAX` is none)?
pub fn alive(pid: u32) -> bool {
    i32::try_from(pid).is_ok_and(draugr::alive)
}

/// The arguments of PID (Linux and Android `/proc/PID/cmdline`, macOS `sysctl KERN_PROCARGS2`; any other platform has
/// none, below); none when they cannot be read.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn command_line(b2: &saman::Blocking, pid: u32) -> Option<Vec<Vec<u8>>> {
    let mut raw = Vec::new();
    eitri::fs::open(b2, format!("/proc/{pid}/cmdline"))
        .ok()?
        .take(1 << 20)
        .read_to_end(&mut raw)
        .ok()?;
    Some(
        raw.split(|b| *b == 0)
            .filter(|a| !a.is_empty())
            .map(<[u8]>::to_vec)
            .collect(),
    )
}

/// The arguments of PID (Linux `/proc/PID/cmdline`, macOS `sysctl KERN_PROCARGS2`); none when they cannot be read.
#[cfg(target_os = "macos")]
pub fn command_line(_b2: &saman::Blocking, pid: u32) -> Option<Vec<Vec<u8>>> {
    // KERN_PROCARGS2: argc (an int), the executable's path, NUL padding, then argc NUL-terminated arguments
    let mut mib = [
        libc::CTL_KERN,
        libc::KERN_PROCARGS2,
        i32::try_from(pid).ok()?,
    ];
    let mut size: libc::size_t = 0;
    let probe = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if probe != 0 || size < 4 {
        return None;
    }
    let mut buf = vec![0u8; size];
    let read = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buf.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if read != 0 || size < 4 {
        return None;
    }
    buf.truncate(size);
    let argc = i32::from_ne_bytes(buf[..4].try_into().ok()?);
    let rest = &buf[4..];
    let path_end = rest.iter().position(|b| *b == 0)?;
    let mut parts = rest[path_end..]
        .split(|b| *b == 0)
        .filter(|a| !a.is_empty());
    Some(
        (0..argc.max(0))
            .map_while(|_| parts.next().map(<[u8]>::to_vec))
            .collect(),
    )
}

/// The arguments of PID on a platform with no way to read them: none, so a lock holder is never taken for a Rust hub
/// and the lock is not stolen (Android stance: unsupported here; Android has `/proc`, so it takes the Linux branch).
#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
pub fn command_line(_pid: u32) -> Option<Vec<Vec<u8>>> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// Processes as the test says: (pid, is it a Lisp hub).
    struct Fake(Vec<(u32, bool)>);

    impl Procs for Fake {
        fn alive(&self, pid: u32) -> bool {
            self.0.iter().any(|p| p.0 == pid)
        }
        fn is_lisp_hub(&self, _b: &saman::Blocking, pid: u32) -> bool {
            self.0.iter().any(|p| p.0 == pid && p.1)
        }
    }

    const YOUNG: Duration = Duration::from_secs(1);
    const OLD: Duration = Duration::from_secs(60);

    #[test]
    fn a_live_lisp_hub_is_respected_busy_or_not() {
        saman::entry(|b| {
            let procs = Fake(vec![(100, true), (200, false)]);
            // alive and a Lisp hub: respected at any age (nothing here asks whether it answers)
            assert_eq!(
                judge_lisp_lock(b, Some(100), OLD, &procs),
                LispLock::Respect
            );
            assert_eq!(
                judge_lisp_lock(b, Some(100), YOUNG, &procs),
                LispLock::Respect
            );
            // alive but another program (a reused pid): taken over
            assert_eq!(
                judge_lisp_lock(b, Some(200), YOUNG, &procs),
                LispLock::TakeOver
            );
            // gone: taken over
            assert_eq!(
                judge_lisp_lock(b, Some(300), YOUNG, &procs),
                LispLock::TakeOver
            );
            // no readable pid: a Lisp hub being made while young, stale when old
            assert_eq!(judge_lisp_lock(b, None, YOUNG, &procs), LispLock::Respect);
            assert_eq!(judge_lisp_lock(b, None, OLD, &procs), LispLock::TakeOver);
        })
        .unwrap();
    }

    #[test]
    fn the_real_processes() {
        saman::entry(|b| {
            let me = std::process::id();
            assert!(alive(me));
            assert!(!System.is_lisp_hub(b, me), "this test is no Lisp hub");
            assert!(command_line(b, me).is_some_and(|a| !a.is_empty()));
            // pid 1 exists and is not ours: EPERM counts as alive
            assert!(alive(1));
            assert!(!alive(0) && !alive(u32::MAX), "not pids");
        })
        .unwrap();
    }

    #[test]
    fn the_holder_is_probed_not_believed() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            // a socket directory is private (the holder refuses one that is not)
            eitri::fs::set_permissions(b, dir.path(), std::fs::Permissions::from_mode(0o700))
                .unwrap();
            let path = dir.path().join("hub-x.sock.lock");
            assert_eq!(holder(b, &path, &Fake(vec![])).unwrap(), Holder::Nobody);
            // a file naming a live pid that nobody holds: no holder
            eitri::fs::write(b, &path, "100 7\n").unwrap();
            assert_eq!(
                holder(b, &path, &Fake(vec![(100, false)])).unwrap(),
                Holder::Nobody
            );
            // held: the file's pid and start time
            let held = acquire(b, &path, &Fake(vec![])).unwrap();
            let me = std::process::id();
            match holder(b, &path, &Fake(vec![])).unwrap() {
                Holder::Ratatoskr {
                    pid: Some(p),
                    start: Some(_),
                    stopping: false,
                } => assert_eq!(p, me),
                other => panic!("{other:?}"),
            }
            // marked: still held, by the same pid, now stopping
            held.mark_stopping().unwrap();
            match holder(b, &path, &Fake(vec![])).unwrap() {
                Holder::Ratatoskr {
                    pid: Some(p),
                    start: Some(_),
                    stopping: true,
                } => assert_eq!(p, me),
                other => panic!("{other:?}"),
            }
            drop(held);
            // the probe released what it took: the lock can be taken
            drop(acquire(b, &path, &Fake(vec![])).unwrap());
            eitri::fs::remove_file(b, &path).unwrap();
            // a Lisp directory: respected while its hub lives, else nobody
            eitri::fs::create_dir(b, &path).unwrap();
            eitri::fs::write(b, path.join("pid"), "100").unwrap();
            assert_eq!(
                holder(b, &path, &Fake(vec![(100, true)])).unwrap(),
                Holder::Lisp { pid: Some(100) }
            );
            assert_eq!(holder(b, &path, &Fake(vec![])).unwrap(), Holder::Nobody);
        })
        .unwrap();
    }

    #[test]
    fn a_dropped_lock_is_free_while_a_child_is_between_fork_and_exec() {
        saman::entry(|b2| {
            // A child forked by any thread of this process shares the lock's open file until its exec closes it (macOS
            // CI: another test's `pre_exec` child kept a dropped lock held, and `restore-pre7` saw a running hub). The
            // child here stops between its fork and its exec until the test lets it go.
            let dir = tempfile::tempdir().unwrap();
            eitri::fs::set_permissions(b2, dir.path(), std::fs::Permissions::from_mode(0o700))
                .unwrap();
            let path = dir.path().join("hub-x.sock.lock");
            let held = acquire(b2, &path, &Fake(vec![])).unwrap();
            // two pipes: the child says it has forked on READY, and waits on GO before its exec
            let (mut ready, mut go) = ([0 as libc::c_int; 2], [0 as libc::c_int; 2]);
            // SAFETY: pipe(2) fills the two-element arrays
            assert_eq!(unsafe { libc::pipe(ready.as_mut_ptr()) }, 0);
            assert_eq!(unsafe { libc::pipe(go.as_mut_ptr()) }, 0);
            let (ready_w, go_r) = (ready[1], go[0]);
            // SAFETY: fork(2); the child calls only write(2), read(2) and _exit(2), all async-signal-safe, and never returns
            let child = unsafe { libc::fork() };
            assert!(child >= 0);
            if child == 0 {
                // SAFETY: only write(2), read(2) and _exit(2) on descriptors this process holds
                unsafe {
                    let mut b = [0u8; 1];
                    libc::write(ready_w, b.as_ptr().cast(), 1);
                    libc::read(go_r, b.as_mut_ptr().cast(), 1);
                    libc::_exit(0);
                }
            }
            let mut b = [0u8; 1];
            // SAFETY: a read of one byte into B from the pipe made above
            assert_eq!(unsafe { libc::read(ready[0], b.as_mut_ptr().cast(), 1) }, 1);
            drop(held);
            assert_eq!(holder(b2, &path, &Fake(vec![])).unwrap(), Holder::Nobody);
            drop(acquire(b2, &path, &Fake(vec![])).unwrap());
            // SAFETY: a write of one byte to the pipe made above, then closing the four ends
            unsafe {
                assert_eq!(libc::write(go[1], b.as_ptr().cast(), 1), 1);
            }
            let mut status = 0;
            // SAFETY: waitpid(2) on the child forked above, once
            assert_eq!(unsafe { libc::waitpid(child, &mut status, 0) }, child);
            assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0);
            for fd in ready.into_iter().chain(go) {
                // SAFETY: each descriptor is one of the pipes' ends, closed once
                unsafe { libc::close(fd) };
            }
        })
        .unwrap();
    }

    #[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
    #[test]
    fn signal_target_takes_the_listener_not_the_lock() {
        saman::entry(|b| {
            // the listener is this process, on a socket it listens on
            let dir = tempfile::tempdir().unwrap();
            eitri::fs::set_permissions(b, dir.path(), std::fs::Permissions::from_mode(0o700))
                .unwrap();
            let path = dir.path().join("hub-x.sock");
            let _listening = eitri::socket::listen_unix(b, &path).unwrap();
            let me = std::process::id();
            let listener = stofn::peer::listener_of(b, &path).unwrap();
            assert_eq!(listener.pid, me);
            let start_of = |p: u32| {
                i32::try_from(p)
                    .ok()
                    .and_then(|p| draugr::start_time(b, p).ok())
            };
            // a lock naming another live process with its true start time (pid 1: no child is forked here, see above):
            // refused, naming both, and nothing is signalled
            // (where pid 1's start time reads, its true one; else any)
            let one = start_of(1).unwrap_or(1);
            let e = signal_target(Some(1), Some(one), &listener, start_of).unwrap_err();
            assert!(
                e.message().contains(&format!("is pid {me}"))
                    && e.message().contains("names pid 1"),
                "{e}"
            );
            assert!(alive(1));
            // the lock naming the listener with its start time: the target
            let mine = start_of(me).unwrap();
            assert_eq!(
                signal_target(Some(me), Some(mine), &listener, start_of),
                Ok(me)
            );
            // the listener's pid with another start time (a reused pid), or gone, or a lock that names nobody: refused
            let e = signal_target(Some(me), Some(mine + 1), &listener, start_of).unwrap_err();
            assert!(e.message().contains("(another process)"), "{e}");
            assert!(signal_target(Some(me), Some(mine), &listener, |_| None).is_err());
            assert!(signal_target(None, Some(mine), &listener, start_of).is_err());
            assert!(signal_target(Some(me), None, &listener, start_of).is_err());
        })
        .unwrap();
    }

    #[test]
    fn the_holder_refuses_a_lock_in_a_directory_open_to_others() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("drgnx");
            eitri::fs::create_dir(b, &dir).unwrap();
            eitri::fs::set_permissions(b, &dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            let path = dir.join("hub-x.sock.lock");
            // held, in a private directory: the holder
            let held = acquire(b, &path, &Fake(vec![])).unwrap();
            assert!(matches!(
                holder(b, &path, &Fake(vec![])).unwrap(),
                Holder::Ratatoskr { pid: Some(_), .. }
            ));
            // a held lock whose text names pid 0: no process
            eitri::fs::write_in_place(b, &path, "0 5\n").unwrap();
            assert_eq!(
                holder(b, &path, &Fake(vec![])).unwrap(),
                Holder::Ratatoskr {
                    pid: None,
                    start: Some(5),
                    stopping: false
                }
            );
            // the same lock with the directory open to others: refused, never "held by" what the file names
            eitri::fs::set_permissions(b, &dir, std::fs::Permissions::from_mode(0o755)).unwrap();
            let e = holder(b, &path, &Fake(vec![])).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
            assert!(e.to_string().contains("is open to other users"), "{e}");
            // a lock file that is a link is not followed (a private directory again)
            eitri::fs::set_permissions(b, &dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            drop(held);
            eitri::fs::remove_file(b, &path).unwrap();
            let elsewhere = root.path().join("elsewhere");
            eitri::fs::write(b, &elsewhere, "1 1\n").unwrap();
            eitri::fs::symlink(b, &elsewhere, &path).unwrap();
            assert!(holder(b, &path, &Fake(vec![])).is_err());
            // no directory: nobody
            assert_eq!(
                holder(b, &root.path().join("gone/hub-x.sock.lock"), &Fake(vec![])).unwrap(),
                Holder::Nobody
            );
        })
        .unwrap();
    }

    /// A hub started by a restart waits a little for the lock its predecessor's exec released: the predecessor's
    /// descriptor goes with the exec, an instant after which an `ensure` could take the lock first.
    #[test]
    fn a_restarted_hub_retries_a_held_lock_and_an_ordinary_start_does_not() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("hub-r.sock.lock");
            let mut held = Some(acquire(b, &path, &Fake(vec![])).unwrap());
            // no retries: held at once
            assert!(matches!(
                acquire_retrying(b, &path, &Fake(vec![]), 0, || panic!("no retry asked")),
                Err(LockError::Held)
            ));
            // retries: the holder lets go during the first pause (its exec), and the second try holds the lock
            let mut pauses = 0;
            let got = acquire_retrying(b, &path, &Fake(vec![]), 5, || {
                pauses += 1;
                held.take();
            });
            assert!(got.is_ok(), "the second try holds the lock");
            assert_eq!(pauses, 1);
            drop(got);
            // a lock that stays held: the tries run out, and the error is the same
            let _again = acquire(b, &path, &Fake(vec![])).unwrap();
            let mut pauses = 0;
            let got = acquire_retrying(b, &path, &Fake(vec![]), 3, || pauses += 1);
            assert!(matches!(got, Err(LockError::Held)));
            assert_eq!(pauses, 3);
        })
        .unwrap();
    }

    #[test]
    fn a_held_lock_refuses_and_a_lisp_directory_is_judged() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("hub-x.sock.lock");
            let first = acquire(b, &path, &Fake(vec![])).unwrap();
            assert!(matches!(
                acquire(b, &path, &Fake(vec![])),
                Err(LockError::Held)
            ));
            assert_eq!(
                eitri::fs::metadata(b, &path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            drop(first);
            // released with the descriptor
            let again = acquire(b, &path, &Fake(vec![])).unwrap();
            drop(again);
            eitri::fs::remove_file(b, &path).unwrap();

            // a live Lisp hub's directory: respected and left as it is
            eitri::fs::create_dir(b, &path).unwrap();
            eitri::fs::write(b, path.join("pid"), "100").unwrap();
            assert!(matches!(
                acquire(b, &path, &Fake(vec![(100, true)])),
                Err(LockError::LispHub { pid: Some(100) })
            ));
            assert_eq!(
                eitri::fs::read_to_string(b, path.join("pid")).unwrap(),
                "100"
            );
            // its pid gone: taken over, the directory replaced by the lock file
            let taken = acquire(b, &path, &Fake(vec![])).unwrap();
            assert!(eitri::fs::is_file(b, &path));
            drop(taken);
            eitri::fs::remove_file(b, &path).unwrap();

            // a fresh directory with no pid yet: a Lisp hub being made
            eitri::fs::create_dir(b, &path).unwrap();
            assert!(matches!(
                acquire(b, &path, &Fake(vec![])),
                Err(LockError::LispHub { pid: None })
            ));
            assert!(eitri::fs::is_dir(b, &path));

            // a link is never followed
            eitri::fs::remove_dir(b, &path).unwrap();
            let target = dir.path().join("elsewhere");
            eitri::fs::symlink(b, &target, &path).unwrap();
            assert!(matches!(
                acquire(b, &path, &Fake(vec![])),
                Err(LockError::Io(_))
            ));
            assert!(!eitri::fs::present(b, &target));
        })
        .unwrap();
    }
}
