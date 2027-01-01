//! The commit of renames on the file system that holds a folder: Linux knows the file system and its way; elsewhere
//! each folder is synced.

use std::os::fd::OwnedFd;

use crate::FsError;
use crate::commit::Commit;

/// Whether the ext4 that FD is on has `fast_commit`, read from its device's superblock (`/dev/block/MAJ:MIN`); none when
/// the device cannot be read (no permission, no such node): then each directory is synced.
#[cfg(target_os = "linux")]
fn ext4_fast_commit(fd: &OwnedFd) -> Option<bool> {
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
    crate::commit::fast_commit_of(&sb)
}

/// The way of the file system FD is on (Linux); elsewhere each directory is synced.
#[cfg(target_os = "linux")]
pub(crate) fn way_of(fd: &OwnedFd) -> Result<Commit, FsError> {
    // `f_type` is an i64 on every v1 target (Linux x64 and arm64)
    let magic: i64 = rustix::fs::fstatfs(fd)?.f_type;
    // the superblock is read only for an ext4, and each time: no cache to go stale
    let fast_commit = if magic == crate::commit::EXT4_MAGIC {
        ext4_fast_commit(fd)
    } else {
        None
    };
    Ok(crate::commit::commit_way(magic, fast_commit))
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn way_of(_fd: &OwnedFd) -> Result<Commit, FsError> {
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
pub(crate) fn btrfs_commit(fd: &OwnedFd) -> Result<(), FsError> {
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
pub(crate) fn btrfs_commit(fd: &OwnedFd) -> Result<(), FsError> {
    crate::commit::fsync_fd(fd)
}

/// Everything written on the file system that holds FD: one `syncfs` (Linux), or an `fsync` of FD where there is none.
pub(crate) fn sync_fs_of(fd: &OwnedFd) -> rustix::io::Result<()> {
    #[cfg(target_os = "linux")]
    return rustix::fs::syncfs(fd);
    #[cfg(not(target_os = "linux"))]
    rustix::fs::fsync(fd)
}
