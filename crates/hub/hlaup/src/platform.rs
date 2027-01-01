//! What hlaup asks of the system: whether a thread can have its own file table, the word that a writer closed a file,
//! and who holds a file open for writing.

use std::path::Path;

use crate::Mode;

#[cfg(target_os = "linux")]
pub(crate) fn probe() -> Mode {
    // `DRGNX_EXE_MODE=lock` takes the lock path on a machine that allows unshare: to run a suite as Docker's default
    // profile would
    if stig::var_os("DRGNX_EXE_MODE").is_some_and(|m| m == "lock") {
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
pub(crate) fn probe() -> Mode {
    Mode::Direct
}

/// F on a thread of its own with its own file table, which starts with only 0, 1 and 2.
#[cfg(target_os = "linux")]
pub(crate) fn private_table<T: Send>(
    _b: &saman::Blocking,
    f: impl FnOnce(&saman::Blocking) -> T + Send,
) -> std::io::Result<T> {
    std::thread::scope(|s| {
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
    })
}

/// A system with no file table of a thread never picks [`Mode::PrivateTable`] ([`probe`]): F runs here.
#[cfg(not(target_os = "linux"))]
pub(crate) fn private_table<T: Send>(
    b: &saman::Blocking,
    f: impl FnOnce(&saman::Blocking) -> T + Send,
) -> std::io::Result<T> {
    Ok(f(b))
}

/// The OS's word that a writer closed a file (Linux: a subscriber of the process's one inotify instance,
/// `eitri::watch`, for `CLOSE_WRITE`). Elsewhere nothing here ever waits: [`held_for_writing`] reads `/proc`, so it says
/// no at once.
pub(crate) struct Closes {
    #[cfg(target_os = "linux")]
    rx: std::sync::mpsc::Receiver<eitri::watch::Event>,
    /// The watch ends as it drops.
    #[cfg(target_os = "linux")]
    _watch: eitri::watch::Watch,
}

#[cfg(target_os = "linux")]
impl Closes {
    pub(crate) fn of(path: &Path) -> std::io::Result<Closes> {
        let (watch, rx) = eitri::watch::watch(eitri::watch::Spec {
            path: path.to_path_buf(),
            kinds: eitri::watch::Kinds::CLOSE_WRITE,
            recursive: false,
        })
        .map_err(std::io::Error::other)?;
        Ok(Closes { rx, _watch: watch })
    }

    /// Wait up to LEFT for a close; the words that came are taken. The error says that none came in time.
    pub(crate) fn word(
        &self,
        b: &saman::Blocking,
        left: std::time::Duration,
    ) -> Result<(), std::sync::mpsc::RecvTimeoutError> {
        saman::recv_timeout(b, &self.rx, left)?;
        while self.rx.try_recv().is_ok() {}
        Ok(())
    }
}

#[cfg(not(target_os = "linux"))]
impl Closes {
    pub(crate) fn of(_path: &Path) -> std::io::Result<Closes> {
        Ok(Closes {})
    }

    pub(crate) fn word(
        &self,
        _b: &saman::Blocking,
        _left: std::time::Duration,
    ) -> Result<(), std::sync::mpsc::RecvTimeoutError> {
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    }
}

/// Whether some process holds the file ID (device, inode) open with write access: `/proc/PID/fd/N` naming it, and
/// `/proc/PID/fdinfo/N` an access mode other than read-only.  A process whose descriptors cannot be read is not one
/// of ours (a fork of this process has our uid).
pub(crate) fn held_for_writing(b: &saman::Blocking, id: (u64, u64)) -> bool {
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
