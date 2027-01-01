//! What the mapped original asks of the system: where a fault was, this thread's `errno`, how a change of the file on
//! disk is seen, and how memory of a mapped file is given back.

use std::fs::File;
use std::ops::Range;
use std::path::Path;

use memmap2::Mmap;

#[cfg(target_os = "linux")]
pub(crate) unsafe fn fault_addr(info: *mut libc::siginfo_t) -> usize {
    unsafe { (*info).si_addr() as usize }
}

#[cfg(not(target_os = "linux"))]
pub(crate) unsafe fn fault_addr(info: *mut libc::siginfo_t) -> usize {
    unsafe { (*info).si_addr as usize }
}

/// Where this thread's `errno` is.
#[cfg(target_os = "linux")]
pub(crate) unsafe fn errno_ptr() -> *mut libc::c_int {
    unsafe { libc::__errno_location() }
}

/// Where this thread's `errno` is.
#[cfg(not(target_os = "linux"))]
pub(crate) unsafe fn errno_ptr() -> *mut libc::c_int {
    unsafe { libc::__error() }
}

/// How a change of the file on disk is seen: a subscriber of the process's one inotify instance (`eitri::watch`).
#[cfg(target_os = "linux")]
pub(crate) struct Watch(eitri::watch::Watch);

#[cfg(target_os = "linux")]
impl Watch {
    pub(crate) fn of(path: &Path, _file: &File) -> villa::Result<Watch> {
        // no function to run: the watch only notes that an event came (`Watch::heard`)
        let watch = eitri::watch::watch_with(
            eitri::watch::Spec {
                path: path.to_path_buf(),
                kinds: eitri::watch::Kinds::MODIFY,
                recursive: false,
            },
            |_| {},
        )?;
        Ok(Watch(watch))
    }

    pub(crate) fn changed(&self, _file: &File) -> bool {
        // the events the kernel queued before this call are taken now: a read that starts after a write returned sees
        // it
        self.0.sync();
        self.0.heard()
    }
}

/// How a change of the file on disk is seen where there is no inotify: its length and modification time.
#[cfg(not(target_os = "linux"))]
pub(crate) struct Watch {
    len: u64,
    mtime: Option<std::time::SystemTime>,
}

#[cfg(not(target_os = "linux"))]
impl Watch {
    pub(crate) fn of(_path: &Path, file: &File) -> villa::Result<Watch> {
        let m = file.metadata()?;
        Ok(Watch {
            len: m.len(),
            mtime: m.modified().ok(),
        })
    }

    pub(crate) fn changed(&self, file: &File) -> bool {
        file.metadata()
            .map(|m| m.len() != self.len || m.modified().ok() != self.mtime)
            .unwrap_or(true)
    }
}

/// The pages of `range` (whole pages of a private, read-only map of a file) are given back; they are read from the file
/// again when they are asked for.
pub(crate) fn release(map: &Mmap, range: Range<usize>) {
    #[cfg(unix)]
    {
        // SAFETY: the map is private, read-only and of a file: no page of it holds anything of its own, so a page that
        // is dropped reads the same file again.
        let done = unsafe {
            map.unchecked_advise_range(memmap2::UncheckedAdvice::DontNeed, range.start, range.len())
        };
        // an advice the kernel does not take costs memory only
        drop(done);
    }
}

/// The bytes of FILE from byte FROM that fill BYTES.
pub(crate) fn read_at(file: &File, bytes: &mut [u8], from: u64) -> std::io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, bytes, from)
}
