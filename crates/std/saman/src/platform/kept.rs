//! The kernel's files that a hardened process cannot open: `/proc/self/task/TID/syscall` and `/proc/self/pagemap`.
//!
//! A process that is not dumpable (the hub and its services, before they hold a key) has these files as root's, mode 0400,
//! so an open fails. A read of a file that was opened before is allowed: the kernel checks that the reader is a thread of
//! the same process. So [`keep`] opens them just before the process is hardened, and the judge's readers read them here.
//!
//! - They are opened for reading only and close-on-exec: no child gets one.
//! - What they say of an address stays in the judge ([`crate::stall::HeldPoll`]). A line for a person has the call's number
//!   and name only ([`crate::stall::call_words`]).
//! - A thread that starts after [`keep`] has no kept file: in a hardened process its call is not known.
//! - A kept file is the thread's, not the number's: when the thread ends it reads nothing, also when the kernel gives its
//!   number to another thread.

use std::fs::File;
use std::os::unix::fs::FileExt;
use std::sync::OnceLock;

struct Kept {
    /// The `syscall` file of each thread that ran at [`keep`], by the thread's kernel id.
    calls: Vec<(i64, File)>,
    pagemap: Option<File>,
}

static KEPT: OnceLock<Kept> = OnceLock::new();

/// Open the files of every thread of this process, for the process's life. Called once, just before the process is
/// hardened and after its runtime has started its workers; a second call changes nothing. Off Linux there are none.
pub fn keep() {
    if !cfg!(target_os = "linux") || KEPT.get().is_some() {
        return;
    }
    // procfs, not a disk (see `super::proc_read`)
    let threads = std::fs::read_dir("/proc/self/task");
    let calls = threads
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let e = e.ok()?;
            let tid = e.file_name().to_str()?.parse().ok()?;
            Some((tid, File::open(e.path().join("syscall")).ok()?))
        })
        .collect();
    let kept = Kept {
        calls,
        pagemap: File::open("/proc/self/pagemap").ok(),
    };
    if KEPT.set(kept).is_err() {
        tracing::debug!("the kernel's files were kept already");
    }
}

/// The text of `/proc/self/task/TID/syscall` now.
pub(crate) fn call_text(tid: i64) -> Option<String> {
    let kept = KEPT.get().and_then(|k| {
        let (_, file) = k.calls.iter().find(|(t, _)| *t == tid)?;
        // one line: a number, six arguments and two addresses
        let mut line = [0u8; 256];
        let n = file.read_at(&mut line, 0).ok()?;
        Some(String::from_utf8_lossy(&line[..n]).into_owned())
    });
    kept.or_else(|| super::proc_read(tid, "syscall"))
}

/// The entry of page PAGE in `/proc/self/pagemap` now.
pub(crate) fn page_entry(page: u64) -> Option<u64> {
    let mut entry = [0u8; 8];
    let read = |file: &File, entry: &mut [u8; 8]| file.read_exact_at(entry, page * 8).ok();
    match KEPT.get().and_then(|k| k.pagemap.as_ref()) {
        Some(file) => read(file, &mut entry)?,
        None => read(&File::open("/proc/self/pagemap").ok()?, &mut entry)?,
    }
    Some(u64::from_ne_bytes(entry))
}

#[cfg(test)]
#[cfg(target_os = "linux")]
mod tests {
    use super::*;

    /// No child gets a kept file, and nothing can be written through one.
    #[test]
    fn the_kept_files_are_read_only_and_closed_on_exec() {
        keep();
        let kept = KEPT.get().expect("kept");
        assert!(!kept.calls.is_empty(), "no thread's file was opened");
        let files = kept.calls.iter().map(|(_, f)| f).chain(&kept.pagemap);
        let mut looked = 0;
        for file in files {
            let on_exec = rustix::io::fcntl_getfd(file).unwrap();
            assert!(on_exec.contains(rustix::io::FdFlags::CLOEXEC));
            let mode = rustix::fs::fcntl_getfl(file).unwrap() & rustix::fs::OFlags::RWMODE;
            assert_eq!(mode, rustix::fs::OFlags::RDONLY);
            looked += 1;
        }
        assert_eq!(looked, kept.calls.len() + 1, "the pagemap was not opened");
    }
}
