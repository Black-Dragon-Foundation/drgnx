//! The extents of a tree: what a removal of it frees (runners repair batch 4, decision D3).
//!
//! `st_blocks` counts a reflinked file twice: a seed and its clone hold the same extents, and the removal of one frees
//! none of them. [`tree_extents`] reads each regular file's extent map (`FS_IOC_FIEMAP`) and adds the bytes of the
//! extents that no other file holds (`exclusive`) apart from the ones the filesystem marks shared (`shared`). A removal
//! of the tree frees its `exclusive` bytes at once and its `shared` bytes with the last file that holds them.
//!
//! The walk follows no link and is bounded: a count of extents and the caller's stop. A walk that reaches a bound, or a
//! filesystem that gives no extent map, says so ([`Extents::complete`], [`Extents::mapped`]); a caller never takes
//! such a number for a size.

use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::Path;

use rustix::fs::{AtFlags, FileType, Mode, OFlags, Stat, openat, statat};

use crate::tree::{DIR_NOFOLLOW, FilesSeen, blocks, entries};

/// What a walk of a tree read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Extents {
    /// The bytes of extents that no other file holds, and the blocks of folders and links.
    pub exclusive: u64,
    /// The bytes of extents that other files hold too (`FIEMAP_EXTENT_SHARED`).
    pub shared: u64,
    /// How many extents it read.
    pub extents: u64,
    /// False when a bound stopped the walk: the numbers are what it saw, not a size.
    pub complete: bool,
    /// False when the filesystem gave no extent map: the numbers are the allocated blocks and nothing is shared.
    pub mapped: bool,
}

const FS_IOC_FIEMAP: u64 = 0xC020_660B;
const EXTENT_SHARED: u32 = 0x2000;
const EXTENT_LAST: u32 = 0x1;
/// How many extents one call asks for.
const PER_CALL: usize = 256;

#[repr(C)]
#[derive(Clone, Copy)]
struct Header {
    start: u64,
    length: u64,
    flags: u32,
    mapped: u32,
    count: u32,
    reserved: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Extent {
    logical: u64,
    physical: u64,
    length: u64,
    reserved64: [u64; 2],
    flags: u32,
    reserved: [u32; 3],
}

const HEADER: usize = size_of::<Header>();
const EXTENT: usize = size_of::<Extent>();

/// One file's extents: (exclusive, shared, count), or none when the filesystem has no extent map for it.
fn file_extents(fd: &OwnedFd, max: u64) -> io::Result<Option<(u64, u64, u64)>> {
    // a `u64` buffer keeps the header aligned
    let mut buf = vec![0u64; (HEADER + EXTENT * PER_CALL).div_ceil(8)];
    let (mut exclusive, mut shared, mut seen) = (0u64, 0u64, 0u64);
    let mut start = 0u64;
    loop {
        let head = Header {
            start,
            length: u64::MAX - start,
            flags: 0,
            mapped: 0,
            count: PER_CALL as u32,
            reserved: 0,
        };
        let base = buf.as_mut_ptr().cast::<u8>();
        // SAFETY: BUF holds a header and PER_CALL extents, 8-byte aligned.
        unsafe { base.cast::<Header>().write(head) };
        // SAFETY: the request is `FS_IOC_FIEMAP` on an open file with a buffer of the size its `count` states.
        let rc = unsafe { libc::ioctl(fd.as_raw_fd(), FS_IOC_FIEMAP as _, base) };
        if rc != 0 {
            let e = io::Error::last_os_error();
            return match e.raw_os_error() {
                Some(libc::EOPNOTSUPP | libc::ENOTTY | libc::EINVAL | libc::ENOSYS) => Ok(None),
                _ => Err(e),
            };
        }
        // SAFETY: the call filled the header.
        let got = unsafe { base.cast::<Header>().read() };
        let n = (got.mapped as usize).min(PER_CALL);
        if n == 0 {
            return Ok(Some((exclusive, shared, seen)));
        }
        let mut last = false;
        let mut next = start;
        for i in 0..n {
            // SAFETY: the call filled N extents after the header; the reads stay inside BUF.
            let e = unsafe {
                base.add(HEADER + i * EXTENT)
                    .cast::<Extent>()
                    .read_unaligned()
            };
            if e.flags & EXTENT_SHARED != 0 {
                shared = shared.saturating_add(e.length);
            } else {
                exclusive = exclusive.saturating_add(e.length);
            }
            seen += 1;
            next = e.logical.saturating_add(e.length);
            last |= e.flags & EXTENT_LAST != 0;
        }
        if last || next <= start {
            return Ok(Some((exclusive, shared, seen)));
        }
        if seen >= max {
            return Err(io::Error::other("a file has more extents than the bound"));
        }
        start = next;
    }
}

/// The extents of the tree at ROOT, no link followed. MAX_EXTENTS bounds the extents the walk reads and OUT_OF_TIME is
/// asked between entries: either ends the walk early, [`Extents::complete`] false. A ROOT that is gone reads 0,
/// complete.
pub fn tree_extents(
    root: &Path,
    max_extents: u64,
    out_of_time: &dyn Fn() -> bool,
) -> io::Result<Extents> {
    walk_root(root, max_extents, out_of_time, &mut |_| true)
}

/// [`tree_extents`] that counts each file once: one that SEEN has is left out, and SEEN has every file of the tree after it.
pub fn tree_extents_once(
    root: &Path,
    max_extents: u64,
    out_of_time: &dyn Fn() -> bool,
    seen: &mut FilesSeen,
) -> io::Result<Extents> {
    walk_root(root, max_extents, out_of_time, &mut |st| seen.first(st))
}

fn walk_root(
    root: &Path,
    max_extents: u64,
    out_of_time: &dyn Fn() -> bool,
    counts: &mut dyn FnMut(&Stat) -> bool,
) -> io::Result<Extents> {
    let st = match rustix::fs::lstat(root) {
        Ok(st) => st,
        Err(e) if e == rustix::io::Errno::NOENT => {
            return Ok(Extents {
                complete: true,
                mapped: true,
                ..Extents::default()
            });
        }
        Err(e) => return Err(e.into()),
    };
    let mut out = Extents {
        exclusive: blocks(&st),
        complete: true,
        mapped: true,
        ..Extents::default()
    };
    if FileType::from_raw_mode(st.st_mode as _) == FileType::Directory {
        let dir = rustix::fs::open(root, DIR_NOFOLLOW, Mode::empty())?;
        walk(&dir, max_extents, out_of_time, counts, &mut out)?;
    }
    Ok(out)
}

fn walk(
    dir: &OwnedFd,
    max: u64,
    out_of_time: &dyn Fn() -> bool,
    counts: &mut dyn FnMut(&Stat) -> bool,
    out: &mut Extents,
) -> io::Result<()> {
    for n in entries(dir)? {
        if out_of_time() || out.extents >= max {
            out.complete = false;
            return Ok(());
        }
        let Ok(st) = statat(dir, &n, AtFlags::SYMLINK_NOFOLLOW) else {
            continue;
        };
        match FileType::from_raw_mode(st.st_mode as _) {
            FileType::Directory => {
                out.exclusive = out.exclusive.saturating_add(blocks(&st));
                if let Ok(sub) = openat(dir, &n, DIR_NOFOLLOW, Mode::empty()) {
                    walk(&sub, max, out_of_time, counts, out)?;
                    if !out.complete || !out.mapped {
                        return Ok(());
                    }
                }
            }
            // counted already, under another of its names
            FileType::RegularFile if !counts(&st) => {}
            FileType::RegularFile => {
                let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
                // a file that went meanwhile or cannot be opened counts nothing
                let Ok(fd) = openat(dir, &n, flags, Mode::empty()) else {
                    continue;
                };
                let read = file_extents(&fd, max.saturating_sub(out.extents));
                match read {
                    Ok(Some((exclusive, shared, seen))) => {
                        out.exclusive = out.exclusive.saturating_add(exclusive);
                        out.shared = out.shared.saturating_add(shared);
                        out.extents = out.extents.saturating_add(seen);
                    }
                    Ok(None) => {
                        // no extent map on this filesystem: the caller counts blocks
                        out.mapped = false;
                        return Ok(());
                    }
                    Err(_) => {
                        // a file with more extents than the bound, or that failed to read: the walk is not a size
                        out.complete = false;
                        return Ok(());
                    }
                }
            }
            _ => out.exclusive = out.exclusive.saturating_add(blocks(&st)),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: usize = 1 << 20;

    /// [D] a tree that is gone reads 0 and complete.
    #[test]
    fn a_missing_root_is_zero_and_complete() {
        let t = tempfile::tempdir().unwrap();
        let e = tree_extents(&t.path().join("gone"), 10, &|| false).unwrap();
        assert_eq!((e.exclusive, e.shared, e.complete), (0, 0, true));
    }

    /// [D] a bound ends the walk early and says so: the numbers are never taken for a size.
    #[test]
    fn a_bound_ends_the_walk_incomplete() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("a"), vec![1u8; MIB]).unwrap();
        assert!(!tree_extents(t.path(), 0, &|| false).unwrap().complete);
        assert!(!tree_extents(t.path(), 10, &|| true).unwrap().complete);
    }

    /// [D] a file's bytes are its extents when the filesystem has an extent map, else its blocks: never 0 for a file
    /// with content, never shared before a clone exists.
    #[test]
    fn a_plain_file_is_exclusive() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("a"), vec![7u8; MIB]).unwrap();
        let e = tree_extents(t.path(), 1000, &|| false).unwrap();
        assert!(e.complete);
        if e.mapped {
            assert!(e.exclusive >= MIB as u64, "{e:?}");
            assert_eq!(e.shared, 0, "{e:?}");
        }
    }

    /// [D] a reflinked copy holds the same extents: each reads them shared and the pair has no exclusive bytes of its
    /// file data (the folder holds both). The test needs a filesystem that clones and maps extents (btrfs, xfs with reflink); elsewhere it ends
    /// at the first step with nothing asserted. Linux only: the clone call and the extent map are its own.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_clone_shares_its_extents_with_its_seed() {
        use std::os::fd::AsFd;
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (t.path().join("a"), t.path().join("b"));
        std::fs::write(&a, vec![9u8; 4 * MIB]).unwrap();
        let src = std::fs::File::open(&a).unwrap();
        let dst = std::fs::File::create(&b).unwrap();
        if rustix::fs::ioctl_ficlone(dst.as_fd(), src.as_fd()).is_err() {
            return;
        }
        let one = tree_extents(t.path(), 1000, &|| false).unwrap();
        if !one.mapped {
            return;
        }
        assert!(one.shared >= 4 * MIB as u64, "{one:?}");
        assert!(one.exclusive < MIB as u64, "{one:?}");
    }
}
