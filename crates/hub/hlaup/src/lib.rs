//! hlaup: files a program writes or copies and then runs.
//!
//! On Linux, `execve` of a file that any process holds open for writing fails with ETXTBSY.  A child forked by
//! another thread copies the process's file table, the write descriptor included, and keeps it until its own `exec`
//! closes it: so a file written here and run at once can fail to start.  A rename keeps the same file, so it does
//! not help.  Two ways keep the descriptor out of every fork, and [`mode`] says which this process uses:
//!
//! - [`Mode::PrivateTable`]: [`private_fds`] does the writing on a thread with its own file table
//!   (`unshare(CLONE_FILES)`), which no other thread's fork copies.  That table starts as a copy of the process's, so
//!   the thread closes all but 0, 1 and 2 first: otherwise a pipe or socket another thread closes would not end until
//!   the writing does.
//! - [`Mode::Lock`]: where `unshare` is refused (Docker's default seccomp profile answers EPERM, and devcontainers use
//!   it) a process-wide lock does the same job: [`private_fds`] (so [`write`] and [`copy`]) holds it shared while its
//!   descriptor is open, and [`spawn`] holds it exclusively from fork to exec.  The guarantee holds against every
//!   spawn that goes through [`spawn`] (draugr's, which starts every job); a raw `Command::spawn` elsewhere is
//!   outside it.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{OnceLock, RwLock};

/// How this process keeps a write descriptor out of other threads' forks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// A thread with its own file table (Linux, `unshare(CLONE_FILES)` allowed).
    PrivateTable,
    /// The process-wide lock (Linux, `unshare` refused).
    Lock,
    /// Neither: not Linux, where a write descriptor does not block `exec`.
    Direct,
}

impl Mode {
    /// The word `doctor` prints.
    pub fn name(self) -> &'static str {
        match self {
            Mode::PrivateTable => "private-table",
            Mode::Lock => "lock",
            Mode::Direct => "direct",
        }
    }
}

/// The mode this process uses, found once: `unshare(CLONE_FILES)` tried on a thread of its own.
pub fn mode() -> Mode {
    process().mode()
}

#[cfg(target_os = "linux")]
fn probe() -> Mode {
    // `DRGNX_EXE_MODE=lock` takes the lock path on a machine that allows unshare: to run a suite as Docker's default
    // profile would
    if std::env::var_os("DRGNX_EXE_MODE").is_some_and(|m| m == "lock") {
        return Mode::Lock;
    }
    let ok = std::thread::scope(|s| {
        s.spawn(|| {
            // SAFETY: CLONE_FILES alone gives the calling thread a copy of the file table; nothing else changes
            unsafe { libc::unshare(libc::CLONE_FILES) == 0 }
        })
        .join()
        .unwrap_or(false)
    });
    if ok { Mode::PrivateTable } else { Mode::Lock }
}

#[cfg(not(target_os = "linux"))]
fn probe() -> Mode {
    Mode::Direct
}

/// The owner of a process's discipline against a write descriptor reaching a fork: how it is kept out ([`Mode`]) and,
/// in [`Mode::Lock`], the fence that is held shared by every open write descriptor and exclusively by every spawn.
///
/// The descriptor table is the process's, so a process has one owner of it ([`process`]); the free functions of this
/// crate ([`write`], [`copy`], [`spawn`], [`private_fds`]) are that owner's. A test makes an owner of its own to
/// try another mode.
pub struct Hlaup {
    mode: Mode,
    /// Holds no data: it orders writers against spawns ([`Mode::Lock`] only).
    forks: RwLock<()>,
}

/// The owner of this process: its mode is found once.
pub fn process() -> &'static Hlaup {
    static PROCESS: OnceLock<Hlaup> = OnceLock::new();
    PROCESS.get_or_init(|| Hlaup::new(probe()))
}

impl Hlaup {
    /// An owner that keeps descriptors out of forks the way MODE says.
    pub fn new(mode: Mode) -> Hlaup {
        Hlaup {
            mode,
            forks: RwLock::new(()),
        }
    }

    /// The mode this owner uses.
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// F's result, F run with descriptors no other thread's fork can copy: in [`Mode::PrivateTable`] on a thread of
    /// its own with its own file table, which starts with only 0, 1 and 2: F opens what it uses; in [`Mode::Lock`]
    /// here with every [`Hlaup::spawn`] held off until F returns; in [`Mode::Direct`] here.  A descriptor F leaves open
    /// is closed when the thread ends (private table); in lock mode it is no longer protected once F returns.  It blocks
    /// (a join, a lock wait), and F gets the token of the thread it runs on.
    pub fn private_fds<T: Send>(
        &self,
        b: &saman::Blocking,
        f: impl FnOnce(&saman::Blocking) -> T + Send,
    ) -> std::io::Result<T> {
        match self.mode {
            #[cfg(target_os = "linux")]
            Mode::PrivateTable => std::thread::scope(|s| {
                s.spawn(|| {
                    // SAFETY: CLONE_FILES alone gives the calling thread a copy of the file table; nothing else changes
                    if unsafe { libc::unshare(libc::CLONE_FILES) } != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    // the copy holds every descriptor of the process: closed here, or a pipe or socket another thread
                    // closes meanwhile would stay open (no EOF) until F ends.  F opens what it needs itself.
                    // SAFETY: closes descriptors 3 and up of this thread's own table, which nothing else uses
                    if unsafe { libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32) } != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    // the thread of its own has no runtime: its own token
                    saman::entry(f).map_err(|e| std::io::Error::other(e.to_string()))
                })
                .join()
                .unwrap_or_else(|p| std::panic::resume_unwind(p))
            }),
            Mode::Lock => {
                let _held = self.forks.read().unwrap_or_else(|e| e.into_inner());
                Ok(f(b))
            }
            _ => Ok(f(b)),
        }
    }

    /// F's result, F being a spawn (`Command::spawn`, which returns once the child has exec'd): in [`Mode::Lock`] no
    /// write descriptor from [`Hlaup::write`] or [`Hlaup::copy`] is open meanwhile, so the child never holds one;
    /// otherwise F runs as it is.  Wrap the spawn only, never the wait for the child.
    pub fn spawn<T>(&self, f: impl FnOnce() -> T) -> T {
        if self.mode == Mode::Lock {
            let _held = self.forks.write().unwrap_or_else(|e| e.into_inner());
            return f();
        }
        f()
    }

    /// PATH made (or replaced) with CONTENTS, mode 0755, its write descriptor never in a table another fork copies.
    pub fn write(
        &self,
        b: &saman::Blocking,
        path: &Path,
        contents: impl AsRef<[u8]>,
    ) -> std::io::Result<()> {
        let contents = contents.as_ref();
        let made = self.private_fds(b, |_b| {
            if let Err(e) = std::fs::remove_file(path)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                return Err(e);
            }
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o755)
                .open(path)?;
            f.write_all(contents)
        })?;
        made?;
        if self.mode == Mode::Lock {
            wait_unshared(b, path)?;
        }
        Ok(())
    }

    /// FROM copied to TO as `std::fs::copy` does (mode included), TO's write descriptor never in a table another fork
    /// copies.
    pub fn copy(&self, b: &saman::Blocking, from: &Path, to: &Path) -> std::io::Result<u64> {
        let made = self.private_fds(b, |_b| std::fs::copy(from, to))?;
        let n = made?;
        if self.mode == Mode::Lock {
            wait_unshared(b, to)?;
        }
        Ok(n)
    }
}

/// [`Hlaup::private_fds`] of this process's owner.
pub fn private_fds<T: Send>(
    b: &saman::Blocking,
    f: impl FnOnce(&saman::Blocking) -> T + Send,
) -> std::io::Result<T> {
    process().private_fds(b, f)
}

/// [`Hlaup::spawn`] of this process's owner.
pub fn spawn<T>(f: impl FnOnce() -> T) -> T {
    process().spawn(f)
}

/// [`Hlaup::write`] of this process's owner.
pub fn write(b: &saman::Blocking, path: &Path, contents: impl AsRef<[u8]>) -> std::io::Result<()> {
    process().write(b, path, contents)
}

/// [`Hlaup::copy`] of this process's owner.
pub fn copy(b: &saman::Blocking, from: &Path, to: &Path) -> std::io::Result<u64> {
    process().copy(b, from, to)
}

/// Until no process holds PATH open for writing (at most a few seconds): the copies of a descriptor of ours that
/// a fork made on another thread keeps until its own `exec`.  Our own is closed by now, so nothing new can take one;
/// the lock keeps out the forks that go through [`spawn`], this waits out the rest (the forks of any other code).
fn wait_unshared(b: &saman::Blocking, path: &Path) -> std::io::Result<()> {
    wait_unshared_within(b, path, std::time::Duration::from_secs(5))
}

fn wait_unshared_within(
    b: &saman::Blocking,
    path: &Path,
    within: std::time::Duration,
) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let id = {
        let m = std::fs::metadata(path)?;
        (m.dev(), m.ino())
    };
    // the OS tells when a writer closes the file; the watch is made before the first look
    let closes = Closes::of(path)?;
    let began = stund::real::instant();
    while held_for_writing(b, id) {
        let left = within.saturating_sub(began.elapsed());
        // timer: deadline — the writer may never close; its close wakes this sooner
        if left.is_zero() || !closes.word(left) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!(
                    "{}: still open for writing in another process after {within:?}",
                    path.display()
                ),
            ));
        }
    }
    Ok(())
}

/// The OS's word that a writer closed a file (Linux: `inotify`, `IN_CLOSE_WRITE`). Elsewhere nothing here ever waits:
/// `held_for_writing` reads `/proc`, so it says no at once.
struct Closes {
    #[cfg(target_os = "linux")]
    fd: std::os::fd::OwnedFd,
}

#[cfg(target_os = "linux")]
impl Closes {
    fn of(path: &Path) -> std::io::Result<Closes> {
        use std::os::fd::FromRawFd;
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(path.as_os_str().as_bytes())
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
        // SAFETY: inotify_init1(2) takes plain flags; the result is a new descriptor of ours.
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: FD is a descriptor that inotify_init1 just made and nothing else owns.
        let fd = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
        // SAFETY: FD is open, C is a NUL-terminated path.
        let w = unsafe {
            libc::inotify_add_watch(
                std::os::fd::AsRawFd::as_raw_fd(&fd),
                c.as_ptr(),
                libc::IN_CLOSE_WRITE,
            )
        };
        if w < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Closes { fd })
    }

    /// Whether a close came, waiting up to LEFT; the words that came are taken.
    fn word(&self, left: std::time::Duration) -> bool {
        let mut p = libc::pollfd {
            fd: std::os::fd::AsRawFd::as_raw_fd(&self.fd),
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = i32::try_from(left.as_millis()).unwrap_or(i32::MAX);
        // SAFETY: one valid pollfd, the count is 1.
        let n = unsafe { libc::poll(&mut p, 1, ms) };
        if n <= 0 {
            // a signal ends the wait with no word: the caller looks again and waits for what is left
            return n < 0
                && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted;
        }
        let mut buf = [0u8; 4096];
        loop {
            // SAFETY: BUF is a valid buffer of its length; the descriptor is non-blocking.
            let r = unsafe {
                libc::read(
                    std::os::fd::AsRawFd::as_raw_fd(&self.fd),
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                )
            };
            if r <= 0 {
                return true;
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
impl Closes {
    fn of(_path: &Path) -> std::io::Result<Closes> {
        Ok(Closes {})
    }

    fn word(&self, _left: std::time::Duration) -> bool {
        false
    }
}

/// Whether some process holds the file ID (device, inode) open with write access: `/proc/PID/fd/N` naming it, and
/// `/proc/PID/fdinfo/N` an access mode other than read-only.  A process whose descriptors cannot be read is not one
/// of ours (a fork of this process has our uid).
fn held_for_writing(b: &saman::Blocking, id: (u64, u64)) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(procs) = std::fs::read_dir("/proc") else {
        return false;
    };
    for p in procs.flatten() {
        let name = p.file_name();
        let name = name.to_string_lossy();
        if !name.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(fds) = std::fs::read_dir(p.path().join("fd")) else {
            continue;
        };
        for fd in fds.flatten() {
            let Ok(m) = std::fs::metadata(fd.path()) else {
                continue;
            };
            if (m.dev(), m.ino()) != id {
                continue;
            }
            let info =
                eitri::read_string(b, &p.path().join("fdinfo").join(fd.file_name()), 1 << 16)
                    .unwrap_or_default();
            let flags = info
                .lines()
                .find_map(|l| l.strip_prefix("flags:"))
                .and_then(|f| u32::from_str_radix(f.trim(), 8).ok())
                .unwrap_or(0);
            if flags & 0o3 != 0 {
                return true;
            }
        }
    }
    false
}

// Linux's: elsewhere nothing here differs from std
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// The private table starts with none of the process's descriptors above 2 (a pipe another thread closes while F
    /// runs ends at once); the process keeps its own.
    #[test]
    fn the_private_table_holds_none_of_the_process_descriptors() {
        if mode() != Mode::PrivateTable {
            return; // unshare refused here (Docker's default profile): the lock tests cover it
        }
        use std::os::fd::AsRawFd;
        let file = std::fs::File::open("/dev/null").unwrap();
        let fd = file.as_raw_fd();
        // SAFETY: F_GETFD only reads the descriptor's flags
        let open = move || unsafe { libc::fcntl(fd, libc::F_GETFD) } != -1;
        let in_private = saman::entry(|b| {
            Hlaup::new(Mode::PrivateTable)
                .private_fds(b, |_b| open())
                .unwrap()
        })
        .unwrap();
        assert!(!in_private, "descriptor {fd} is open in the private table");
        assert!(open(), "descriptor {fd} is still open here");
    }

    /// Each of 300 files, made and run at once while 4 threads spawn all along (through the owner's `spawn`, as the
    /// hub's spawns do), starts: none is busy.
    fn starts_while_other_threads_fork(
        b: &saman::Blocking,
        mode: Mode,
        make: impl Fn(&saman::Blocking, &Hlaup, &Path, &Path),
    ) {
        starts_while_threads_fork(b, mode, make, true)
    }

    /// [`starts_while_other_threads_fork`] with the forking threads WRAPPED (through the owner's `spawn`) or RAW (a plain
    /// `Command`, as the rest of a crate's code and tests spawn).
    fn starts_while_threads_fork(
        b: &saman::Blocking,
        mode: Mode,
        make: impl Fn(&saman::Blocking, &Hlaup, &Path, &Path),
        wrapped: bool,
    ) {
        let owner = Hlaup::new(mode);
        // one at a time: the other test's raw spawns are outside the lock, as any raw spawn is
        static ONE_AT_A_TIME: saman::Serial = saman::Serial::new();
        let _turn = ONE_AT_A_TIME.enter(b);
        use std::sync::atomic::{AtomicBool, Ordering};
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("src");
        eitri::replace_file(b, &src, b"#!/bin/sh\nexit 0\n").unwrap();
        let stop = AtomicBool::new(false);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    while !stop.load(Ordering::Relaxed) {
                        let child = owner.spawn(|| std::process::Command::new("/bin/true").spawn());
                        child.and_then(|mut c| c.wait()).expect("/bin/true runs");
                    }
                });
            }
            let mut busy = 0;
            for i in 0..300 {
                let p = d.path().join(format!("x{i}"));
                make(b, &owner, &src, &p);
                let started = if wrapped {
                    owner.spawn(|| std::process::Command::new(&p).spawn())
                } else {
                    std::process::Command::new(&p).spawn()
                };
                match started {
                    Ok(mut c) => assert!(c.wait().unwrap().success()),
                    Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) => busy += 1,
                    Err(e) => panic!("{}: {e}", p.display()),
                }
            }
            stop.store(true, Ordering::Relaxed);
            assert_eq!(busy, 0, "{busy} of 300 failed to start: ETXTBSY");
        });
    }

    fn write_then_copy(b: &saman::Blocking, owner: &Hlaup, src: &Path, p: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(src, std::fs::Permissions::from_mode(0o755)).unwrap();
        if p.file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .ends_with(['0', '2', '4', '6', '8'])
        {
            owner.write(b, p, b"#!/bin/sh\nexit 0\n").unwrap();
        } else {
            owner.copy(b, src, p).unwrap();
        }
    }

    #[test]
    fn a_file_written_or_copied_here_starts_while_other_threads_fork() {
        saman::entry(|b| {
            if mode() != Mode::PrivateTable {
                return;
            }
            starts_while_other_threads_fork(b, Mode::PrivateTable, write_then_copy);
        })
        .unwrap();
    }

    /// `unshare` refused (Docker's default seccomp profile): the lock keeps the same guarantee.
    #[test]
    fn the_lock_keeps_a_file_written_or_copied_here_from_being_busy() {
        saman::entry(|b| {
            starts_while_other_threads_fork(b, Mode::Lock, write_then_copy);
        })
        .unwrap();
    }

    /// In lock mode a fork that does NOT go through `spawn` (the rest of the code, a test's own threads) is outside the
    /// lock, so `write` and `copy` also wait until no process holds the file open for writing (a fork's copy of the
    /// descriptor, until its exec): a file made here is never busy.
    #[test]
    fn the_lock_mode_keeps_a_file_from_being_busy_against_raw_forks_too() {
        saman::entry(|b| {
            starts_while_threads_fork(b, Mode::Lock, write_then_copy, false);
        })
        .unwrap();
    }

    /// A fork's copy of the write descriptor, held by a child that has not exec'd yet (here: a shell that opened the file
    /// for writing and waits for a line): `held_for_writing` sees it while it is there and not once it is gone, and the
    /// file then starts; `wait_unshared` returns at once with nothing holding it.
    #[test]
    fn a_copy_of_the_write_descriptor_in_a_child_is_seen_until_it_is_gone() {
        saman::entry(|b| {
            use std::io::{BufRead, Write};
            use std::os::unix::fs::MetadataExt;
            let d = tempfile::tempdir().unwrap();
            let p = d.path().join("x");
            Hlaup::new(Mode::Direct)
                .write(b, &p, b"#!/bin/sh\nexit 0\n")
                .unwrap();
            let m = std::fs::metadata(&p).unwrap();
            let id = (m.dev(), m.ino());
            let mut holder = std::process::Command::new("sh")
                .arg("-c")
                .arg("exec 3>>\"$0\"; echo held; read go")
                .arg(&p)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let mut line = String::new();
            std::io::BufReader::new(holder.stdout.take().unwrap())
                .read_line(&mut line)
                .unwrap();
            assert_eq!(line, "held\n");
            assert!(
                held_for_writing(b, id),
                "the child's write descriptor is not seen"
            );
            writeln!(holder.stdin.take().unwrap(), "go").unwrap();
            holder.wait().unwrap();
            assert!(!held_for_writing(b, id), "seen after the child is gone");
            wait_unshared(b, &p).unwrap();
            assert!(
                std::process::Command::new(&p).status().unwrap().success(),
                "busy after the wait"
            );
        })
        .unwrap();
    }

    /// A descriptor that stays open past the wait is an error naming the file, never a silent pass.
    #[test]
    fn a_file_still_held_after_the_wait_is_an_error_naming_it() {
        saman::entry(|b| {
            use std::io::{BufRead, Write};
            let d = tempfile::tempdir().unwrap();
            let p = d.path().join("held.sh");
            Hlaup::new(Mode::Direct)
                .write(b, &p, b"#!/bin/sh\nexit 0\n")
                .unwrap();
            let mut holder = std::process::Command::new("sh")
                .arg("-c")
                .arg("exec 3>>\"$0\"; echo held; read go")
                .arg(&p)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let mut line = String::new();
            std::io::BufReader::new(holder.stdout.take().unwrap())
                .read_line(&mut line)
                .unwrap();
            let e = wait_unshared_within(b, &p, std::time::Duration::from_millis(30)).unwrap_err();
            assert_eq!(e.kind(), std::io::ErrorKind::TimedOut);
            assert!(e.to_string().contains("held.sh"), "{e}");
            writeln!(holder.stdin.take().unwrap(), "go").unwrap();
            holder.wait().unwrap();
        })
        .unwrap();
    }

    /// The probe agrees with what `unshare` does on this machine, and only a refusal ever gives the lock.
    #[test]
    fn the_mode_follows_whether_unshare_is_allowed() {
        if std::env::var_os("DRGNX_EXE_MODE").is_some() {
            return; // the override decides
        }
        let allowed = std::thread::scope(|s| {
            // SAFETY: CLONE_FILES alone gives the calling thread a copy of the file table
            s.spawn(|| unsafe { libc::unshare(libc::CLONE_FILES) } == 0)
                .join()
                .unwrap()
        });
        assert_eq!(
            mode(),
            if allowed {
                Mode::PrivateTable
            } else {
                Mode::Lock
            }
        );
    }
}
