//! One hub per data dir (design 3.2; review I2, I3): an exclusive `flock` on `hub-HASH.sock.lock`, held for the hub's
//! life (the kernel drops it when the process ends, so a crashed hub leaves no stale lock), with `"PID START_TIME\n"`
//! inside for display.  A hub that has stopped serving and only writes its store's queue before it ends marks the file
//! `"PID START_TIME stopping\n"` ([`Lock::mark_stopping`]): `stop` is answered by that mark, and `ensure` waits for the
//! release before it starts a hub, so two hubs never write the same store.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

/// The lock, held until dropped (the drop unlocks: [`eitri::LockFile`]).
pub struct Lock {
    _file: eitri::LockFile,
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
    match holder(b2, path) {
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

#[derive(Debug)]
pub enum LockError {
    /// Another Ratatoskr holds the lock (exit 3).
    Held,
    /// The lock cannot be taken for another reason (exit 1).
    Io(io::Error),
}

/// What the lock needs to know about other processes; the tests give their own.
pub trait Procs {
    /// `kill(pid, 0)` succeeds or fails with EPERM, and the process has not ended (a zombie has).
    fn alive(&self, pid: u32) -> bool;
}

/// The real processes.
pub struct System;

impl Procs for System {
    fn alive(&self, pid: u32) -> bool {
        alive(pid)
    }
}

/// Set (to `1`) by a hub that re-executes itself for a restart, so the new image retries the lock it finds held.
pub const RESTARTED: &str = "RATATOSKR_RESTARTED";

/// [`acquire`], trying again up to TRIES times (calling PAUSE before each) while another process holds the lock: a hub
/// started by a restart (`RATATOSKR_RESTARTED`) waits for the lock its predecessor let go of with its exec.  Any other
/// answer comes at once.
pub fn acquire_retrying(
    b: &saman::Blocking,
    path: &Path,
    tries: u32,
    mut pause: impl FnMut(),
) -> Result<Lock, LockError> {
    let mut left = tries;
    loop {
        match acquire(b, path) {
            Err(LockError::Held) if left > 0 => {
                left -= 1;
                pause();
            }
            other => return other,
        }
    }
}

/// Take the lock at PATH (`hub-HASH.sock.lock`).
pub fn acquire(b: &saman::Blocking, path: &Path) -> Result<Lock, LockError> {
    let mut file = eitri::open_lock(b, path, 0o600).map_err(|e| match e {
        eitri::FsError::NotRegular => LockError::Io(io::Error::other(format!(
            "{} is not a hub lock file (it is a directory or another kind of file): remove it with `rm -r {}`",
            path.display(),
            path.display()
        ))),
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

/// Why [`hold`] did not take the hub's lock.
#[derive(Debug)]
pub enum HoldError {
    /// A hub, or another change to the store files, holds it.
    Held,
    /// The folder of the lock is not there and cannot be made, or it is not this user's private one.
    Folder(PathBuf, io::Error),
    /// The lock file cannot be opened or locked; nobody is known to hold it.
    File(PathBuf, io::Error),
}

impl std::fmt::Display for HoldError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HoldError::Held => f.write_str("the hub's lock is still held"),
            HoldError::Folder(dir, e) => {
                write!(
                    f,
                    "the folder of the hub's lock cannot be made: {}: {e}",
                    dir.display()
                )
            }
            HoldError::File(path, e) => {
                write!(
                    f,
                    "the hub's lock file cannot be opened: {}: {e}",
                    path.display()
                )
            }
        }
    }
}

/// Take the lock of ENV's hub in the place of a hub: the caller is the store files' one writer until the lock drops. The
/// folder is made first, as the hub makes it at its start: no hub has made it on a new machine, and a restart of the
/// machine empties the runtime folder.
pub fn hold(b: &saman::Blocking, env: &runstav::paths::Env) -> Result<Lock, HoldError> {
    let path = runstav::paths::lock_path(&runstav::paths::socket_path(b, env));
    if let Some(dir) = path.parent() {
        runstav::paths::private_dir(b, dir).map_err(|e| HoldError::Folder(dir.to_path_buf(), e))?;
    }
    acquire(b, &path).map_err(|e| match e {
        LockError::Held => HoldError::Held,
        LockError::Io(e) => HoldError::File(path, e),
    })
}

/// What holds the lock at a path, seen from another process (`ensure`, `stop`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Holder {
    /// Nothing: no file, or a file nobody holds.
    Nobody,
    /// A Ratatoskr holds the `flock`; the file says `"PID START_TIME"` (none where it does not read), and STOPPING when
    /// it has stopped serving and finishes its store ([`Lock::mark_stopping`]).
    Ratatoskr {
        pid: Option<u32>,
        start: Option<u64>,
        stopping: bool,
    },
}

/// Who holds the lock at PATH.  Its directory must pass [`runstav::paths::trusted_dir`] first (refused: an error; not
/// there: nobody), and the file is read through it, never through a link, and only when it is this user's.  A
/// Ratatoskr's file is probed with `flock(LOCK_SH|LOCK_NB)`: it succeeding means nobody holds it (released again
/// by an explicit unlock), so a stale file naming a live pid is no holder at all. The probe is shared, so two probes at
/// the same moment do not take each other for a holder.
pub fn holder(b: &saman::Blocking, path: &Path) -> io::Result<Holder> {
    let dir = match runstav::paths::trusted_dir(b, path.parent().unwrap_or(Path::new("/"))) {
        Ok(d) => d,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Holder::Nobody),
        Err(e) => return Err(e),
    };
    let name = Path::new(path.file_name().unwrap_or_default());
    let mut file = match runstav::paths::open_in_trusted(b, &dir, name) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Holder::Nobody),
        Err(e) => return Err(e),
    };
    match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => {
            // released by name, not by the close: a child forked meanwhile shares this open file (see `eitri::LockFile`)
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

/// Does PID run ([`draugr::alive`]; a number above `i32::MAX` is none)? A process that ended and that nobody has waited for
/// yet (a zombie) does not.
pub fn alive(pid: u32) -> bool {
    i32::try_from(pid).is_ok_and(|p| draugr::alive(p) && !stofn::peer::zombie(p))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn the_real_processes() {
        let me = std::process::id();
        assert!(alive(me));
        // pid 1 exists and is not ours: EPERM counts as alive
        assert!(alive(1));
        assert!(!alive(0) && !alive(u32::MAX), "not pids");
    }

    // a hub that ended and that nobody has waited for yet runs no more: the wait for its end is over
    #[test]
    fn a_zombie_is_no_process() {
        use stofn::proc::{Command, Io};
        saman::entry(|b| {
            let mut child = Command::new("true")
                .spawn(b, Io::Null, Io::Null, Io::Null)
                .unwrap();
            let pid = child.id();
            ended(pid);
            assert!(!alive(pid), "ended, not reaped");
            child.wait().unwrap();
            assert!(!alive(pid));
        })
        .unwrap();
    }

    /// Waits until the child PID ended, and leaves it as it is: from then on it is a zombie.
    fn ended(pid: u32) {
        use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};
        let pid = Pid::from_raw(pid as i32).unwrap();
        waitid(
            WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
        )
        .unwrap();
    }

    /// A lock directory an older hub left (a plain directory at the lock's path) is never taken over or judged: the
    /// lock cannot be opened, and nothing there is touched.
    #[test]
    fn a_directory_at_the_lock_path_is_an_error_and_is_left_alone() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            eitri::fs::set_permissions(b, dir.path(), std::fs::Permissions::from_mode(0o700))
                .unwrap();
            let path = dir.path().join("hub-x.sock.lock");
            eitri::fs::create_dir(b, &path).unwrap();
            eitri::fs::write(b, path.join("pid"), "100").unwrap();
            match acquire(b, &path) {
                Err(LockError::Io(e)) => {
                    let said = e.to_string();
                    assert!(
                        said.contains(&path.display().to_string())
                            && said.contains("not a hub lock file")
                            && said.contains("rm -r"),
                        "{said}"
                    );
                }
                other => panic!("{:?}", other.map(|_| ())),
            }
            assert_eq!(
                eitri::fs::read_to_string(b, path.join("pid")).unwrap(),
                "100"
            );
        })
        .unwrap();
    }

    // [D] a look of another process at the same moment is no holder: both see that nobody holds the lock
    #[test]
    fn a_look_at_the_lock_is_not_taken_for_a_holder() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            eitri::fs::set_permissions(b, dir.path(), std::fs::Permissions::from_mode(0o700))
                .unwrap();
            let path = dir.path().join("hub-x.sock.lock");
            eitri::fs::write(b, &path, "100 7\n").unwrap();
            // the other look, held in the middle
            let other = eitri::fs::open(b, &path).unwrap();
            rustix::fs::flock(&other, rustix::fs::FlockOperation::NonBlockingLockShared).unwrap();
            assert_eq!(holder(b, &path).unwrap(), Holder::Nobody);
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
            assert_eq!(holder(b, &path).unwrap(), Holder::Nobody);
            // a file naming a live pid that nobody holds: no holder
            eitri::fs::write(b, &path, "100 7\n").unwrap();
            assert_eq!(holder(b, &path).unwrap(), Holder::Nobody);
            // held: the file's pid and start time
            let held = acquire(b, &path).unwrap();
            let me = std::process::id();
            match holder(b, &path).unwrap() {
                Holder::Ratatoskr {
                    pid: Some(p),
                    start: Some(_),
                    stopping: false,
                } => assert_eq!(p, me),
                other => panic!("{other:?}"),
            }
            // marked: still held, by the same pid, now stopping
            held.mark_stopping().unwrap();
            match holder(b, &path).unwrap() {
                Holder::Ratatoskr {
                    pid: Some(p),
                    start: Some(_),
                    stopping: true,
                } => assert_eq!(p, me),
                other => panic!("{other:?}"),
            }
            drop(held);
            // the probe released what it took: the lock can be taken
            drop(acquire(b, &path).unwrap());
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
            let held = acquire(b2, &path).unwrap();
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
            assert_eq!(holder(b2, &path).unwrap(), Holder::Nobody);
            drop(acquire(b2, &path).unwrap());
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
            let held = acquire(b, &path).unwrap();
            assert!(matches!(
                holder(b, &path).unwrap(),
                Holder::Ratatoskr { pid: Some(_), .. }
            ));
            // a held lock whose text names pid 0: no process
            eitri::fs::write_in_place(b, &path, "0 5\n").unwrap();
            assert_eq!(
                holder(b, &path).unwrap(),
                Holder::Ratatoskr {
                    pid: None,
                    start: Some(5),
                    stopping: false
                }
            );
            // the same lock with the directory open to others: refused, never "held by" what the file names
            eitri::fs::set_permissions(b, &dir, std::fs::Permissions::from_mode(0o755)).unwrap();
            let e = holder(b, &path).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
            assert!(e.to_string().contains("is open to other users"), "{e}");
            // a lock file that is a link is not followed (a private directory again)
            eitri::fs::set_permissions(b, &dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            drop(held);
            eitri::fs::remove_file(b, &path).unwrap();
            let elsewhere = root.path().join("elsewhere");
            eitri::fs::write(b, &elsewhere, "1 1\n").unwrap();
            eitri::fs::symlink(b, &elsewhere, &path).unwrap();
            assert!(holder(b, &path).is_err());
            // no directory: nobody
            assert_eq!(
                holder(b, &root.path().join("gone/hub-x.sock.lock")).unwrap(),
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
            let mut held = Some(acquire(b, &path).unwrap());
            // no retries: held at once
            assert!(matches!(
                acquire_retrying(b, &path, 0, || panic!("no retry asked")),
                Err(LockError::Held)
            ));
            // retries: the holder lets go during the first pause (its exec), and the second try holds the lock
            let mut pauses = 0;
            let got = acquire_retrying(b, &path, 5, || {
                pauses += 1;
                held.take();
            });
            assert!(got.is_ok(), "the second try holds the lock");
            assert_eq!(pauses, 1);
            drop(got);
            // a lock that stays held: the tries run out, and the error is the same
            let _again = acquire(b, &path).unwrap();
            let mut pauses = 0;
            let got = acquire_retrying(b, &path, 3, || pauses += 1);
            assert!(matches!(got, Err(LockError::Held)));
            assert_eq!(pauses, 3);
        })
        .unwrap();
    }

    #[test]
    fn a_held_lock_refuses_and_a_link_is_not_followed() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("hub-x.sock.lock");
            let first = acquire(b, &path).unwrap();
            assert!(matches!(acquire(b, &path), Err(LockError::Held)));
            assert_eq!(
                eitri::fs::metadata(b, &path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            drop(first);
            // released with the descriptor
            let again = acquire(b, &path).unwrap();
            drop(again);
            eitri::fs::remove_file(b, &path).unwrap();

            // a link is never followed
            let target = dir.path().join("elsewhere");
            eitri::fs::symlink(b, &target, &path).unwrap();
            assert!(matches!(acquire(b, &path), Err(LockError::Io(_))));
            assert!(!eitri::fs::present(b, &target));
        })
        .unwrap();
    }
}
