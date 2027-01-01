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

mod platform;
use platform::{Closes, held_for_writing, private_table, probe};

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
            Mode::PrivateTable => private_table(b, f),
            Mode::Lock => {
                let _held = self.forks.read().unwrap_or_else(|e| e.into_inner());
                Ok(f(b))
            }
            Mode::Direct => Ok(f(b)),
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
        if left.is_zero() || closes.word(b, left).is_err() {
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

// Linux's: elsewhere nothing here differs from std
#[cfg(all(test, target_os = "linux"))]
#[path = "platform/tests.rs"]
mod tests;
