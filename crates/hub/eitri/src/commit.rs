//! The commit of a caller's metadata changes (renames) without the data that other writers left: the barrier that puts
//! a record after the renames it describes. A `syncfs` writes every dirty page of the whole file system, so its time
//! follows what other jobs wrote (desktop, 2026-12-21: 90 s for a merge of 76 entries); the renames need only their own
//! commit, in the file system's order.
//!
//! - **btrfs:** the transaction commit (`BTRFS_IOC_START_SYNC`, then `BTRFS_IOC_WAIT_SYNC` of its transaction). Without
//!   the mount option `flushoncommit` it writes the metadata, not the other files' delayed data.
//! - **xfs, and ext4 without `fast_commit`:** the journal or the log is one ordered sequence: an `fsync` of the
//!   directory changed last forces it through every earlier rename. An ext4 with `fast_commit`, or one whose superblock
//!   cannot be read (the feature is not known), syncs each directory.
//! - **any other file system, and macOS:** an `fsync` of each directory, in the order given.

use std::path::{Path, PathBuf};

use crate::FsError;

/// How the commit is made on a file system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Commit {
    /// The btrfs transaction commit.
    Btrfs,
    /// One `fsync` of the directory changed last (an ordered journal or log).
    Journal,
    /// An `fsync` of each directory, in order.
    EachDir,
}

/// `statfs`'s `f_type` of btrfs, ext4 (and ext2, ext3) and xfs.
const BTRFS_MAGIC: i64 = 0x9123_683e;
const EXT4_MAGIC: i64 = 0xEF53;
const XFS_MAGIC: i64 = 0x5846_5342;

/// The way of the file system whose `statfs` type is MAGIC; FAST_COMMIT: whether an ext4 has the feature `fast_commit`
/// (none: it cannot be told).
pub fn commit_way(magic: i64, fast_commit: Option<bool>) -> Commit {
    match magic {
        BTRFS_MAGIC => Commit::Btrfs,
        XFS_MAGIC => Commit::Journal,
        // a fast commit writes only the inodes an fsync names, out of the journal's order: one fsync is proof only
        // where the feature is known to be off
        EXT4_MAGIC if fast_commit == Some(false) => Commit::Journal,
        _ => Commit::EachDir,
    }
}

/// `s_magic` (u16) and `s_feature_compat` (u32) in the ext4 superblock, and the compat flag `fast_commit`.
const SB_MAGIC_AT: usize = 0x38;
const SB_COMPAT_AT: usize = 0x5C;
const COMPAT_FAST_COMMIT: u32 = 0x400;

/// Whether the ext4 superblock SB (the 1024 bytes at offset 1024 of its device) has the feature `fast_commit`; none
/// when SB is no ext4 superblock.
pub fn fast_commit_of(sb: &[u8]) -> Option<bool> {
    let magic = u16::from_le_bytes(sb.get(SB_MAGIC_AT..SB_MAGIC_AT + 2)?.try_into().ok()?);
    if i64::from(magic) != EXT4_MAGIC {
        return None;
    }
    let compat = u32::from_le_bytes(sb.get(SB_COMPAT_AT..SB_COMPAT_AT + 4)?.try_into().ok()?);
    Some(compat & COMPAT_FAST_COMMIT != 0)
}

/// Whether the ext4 that FD is on has `fast_commit`, read from its device's superblock (`/dev/block/MAJ:MIN`); none when
/// the device cannot be read (no permission, no such node): then each directory is synced.
#[cfg(target_os = "linux")]
fn ext4_fast_commit(fd: &rustix::fd::OwnedFd) -> Option<bool> {
    use std::os::unix::fs::FileExt;
    let st = rustix::fs::fstat(fd).ok()?;
    let dev = format!(
        "/dev/block/{}:{}",
        rustix::fs::major(st.st_dev),
        rustix::fs::minor(st.st_dev)
    );
    let file = std::fs::File::open(dev).ok()?;
    let mut sb = [0u8; 1024];
    file.read_exact_at(&mut sb, 1024).ok()?;
    fast_commit_of(&sb)
}

/// The metadata changes in DIRS (the directories a caller changed, the last changed last) committed: durable, in the
/// file system's order, before this returns. The way it took is returned. No DIRS: nothing to commit. All DIRS are on
/// one file system (a caller's renames never cross one).
pub fn commit_metadata(dirs: &[PathBuf]) -> Result<Commit, FsError> {
    #[cfg(any(test, feature = "test-support"))]
    crate::write::COMMITS.with(|c| c.set(c.get() + 1));
    let Some(last) = dirs.last() else {
        return Ok(Commit::EachDir);
    };
    let fd = crate::write::open_dir_fd(last)?;
    let way = way_of(&fd)?;
    match way {
        Commit::Btrfs => btrfs_commit(&fd)?,
        Commit::Journal => fsync_fd(&fd)?,
        Commit::EachDir => {
            for d in dirs {
                fsync_dir(d)?;
            }
        }
    }
    Ok(way)
}

/// The way of the file system FD is on (Linux); elsewhere each directory is synced.
#[cfg(target_os = "linux")]
fn way_of(fd: &rustix::fd::OwnedFd) -> Result<Commit, FsError> {
    // `f_type` is an i64 on every v1 target (Linux x64 and arm64)
    let magic: i64 = rustix::fs::fstatfs(fd)?.f_type;
    // the superblock is read only for an ext4, and each time: no cache to go stale
    let fast_commit = if magic == EXT4_MAGIC {
        ext4_fast_commit(fd)
    } else {
        None
    };
    Ok(commit_way(magic, fast_commit))
}

#[cfg(not(target_os = "linux"))]
fn way_of(_fd: &rustix::fd::OwnedFd) -> Result<Commit, FsError> {
    Ok(Commit::EachDir)
}

/// `BTRFS_IOC_START_SYNC` (`_IOR(0x94, 24, u64)`): the current transaction starts its commit; its id comes back.
#[cfg(target_os = "linux")]
const BTRFS_IOC_START_SYNC: u64 = 0x8008_9418;
/// `BTRFS_IOC_WAIT_SYNC` (`_IOW(0x94, 22, u64)`): wait for the commit of the transaction given.
#[cfg(target_os = "linux")]
const BTRFS_IOC_WAIT_SYNC: u64 = 0x4008_9416;

/// The btrfs transaction that holds the renames committed: started, then waited for.
#[cfg(target_os = "linux")]
fn btrfs_commit(fd: &rustix::fd::OwnedFd) -> Result<(), FsError> {
    use std::os::fd::AsRawFd;
    let mut transid: u64 = 0;
    // SAFETY: the request is `BTRFS_IOC_START_SYNC` on an open directory of a btrfs, with a `u64` for its answer.
    let rc = unsafe {
        libc::ioctl(
            fd.as_raw_fd(),
            BTRFS_IOC_START_SYNC as _,
            &mut transid as *mut u64,
        )
    };
    if rc != 0 {
        return Err(FsError::from(std::io::Error::last_os_error()));
    }
    // SAFETY: the request is `BTRFS_IOC_WAIT_SYNC` with a pointer to the transaction id it waits for.
    let rc = unsafe {
        libc::ioctl(
            fd.as_raw_fd(),
            BTRFS_IOC_WAIT_SYNC as _,
            &transid as *const u64,
        )
    };
    if rc != 0 {
        return Err(FsError::from(std::io::Error::last_os_error()));
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn btrfs_commit(fd: &rustix::fd::OwnedFd) -> Result<(), FsError> {
    fsync_fd(fd)
}

/// One `fsync` of the directory DIR.
fn fsync_dir(dir: &Path) -> Result<(), FsError> {
    fsync_fd(&crate::write::open_dir_fd(dir)?)
}

/// One `fsync` of the open directory FD; a file system with no directory sync (`EINVAL`, `ENOTSUP`) is fine.
fn fsync_fd(fd: &rustix::fd::OwnedFd) -> Result<(), FsError> {
    match rustix::fs::fsync(fd) {
        Ok(()) | Err(rustix::io::Errno::INVAL | rustix::io::Errno::NOTSUP) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [A] the way follows the file system: btrfs commits its transaction, ext4 and xfs force their ordered journal with
    // one directory, any other syncs each directory
    #[test]
    fn the_commit_way_follows_the_file_system() {
        assert_eq!(commit_way(0x9123_683e, None), Commit::Btrfs, "btrfs");
        assert_eq!(commit_way(0xEF53, Some(false)), Commit::Journal, "ext4");
        assert_eq!(commit_way(0x5846_5342, None), Commit::Journal, "xfs");
        assert_eq!(commit_way(0x0102_1994, None), Commit::EachDir, "tmpfs");
    }

    // [A] (the manager, 2026-12-22) one fsync on ext4 only where the mount is known to have no `fast_commit`: with it,
    // or when it cannot be told, each directory is synced; xfs keeps its one fsync
    #[test]
    fn ext4_takes_one_fsync_only_when_fast_commit_is_known_off() {
        assert_eq!(commit_way(0xEF53, Some(false)), Commit::Journal);
        assert_eq!(
            commit_way(0xEF53, Some(true)),
            Commit::EachDir,
            "fast_commit"
        );
        assert_eq!(commit_way(0xEF53, None), Commit::EachDir, "cannot tell");
        assert_eq!(commit_way(0x5846_5342, None), Commit::Journal, "xfs");
    }

    // [A] the superblock's compat flags say `fast_commit` (0x400 at 0x5C); no ext4 magic (0xEF53 at 0x38): cannot tell
    #[test]
    fn the_superblock_says_whether_fast_commit_is_on() {
        let sb = |compat: u32| {
            let mut b = vec![0u8; 1024];
            b[0x38..0x3A].copy_from_slice(&0xEF53u16.to_le_bytes());
            b[0x5C..0x60].copy_from_slice(&compat.to_le_bytes());
            b
        };
        assert_eq!(fast_commit_of(&sb(0x400 | 0x4)), Some(true));
        assert_eq!(fast_commit_of(&sb(0x4)), Some(false));
        let mut not_ext4 = sb(0x400);
        not_ext4[0x38] = 0;
        assert_eq!(fast_commit_of(&not_ext4), None, "no magic");
        assert_eq!(fast_commit_of(&[0u8; 16]), None, "short");
    }
}
