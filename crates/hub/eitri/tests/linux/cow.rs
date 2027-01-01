//! The NOCOW flag read with rustix directly, never through eitri.

use std::path::Path;

/// What the file system says of FILE: `Some(flag)` on btrfs, `None` on any other file system.
pub fn oracle(file: &Path) -> Option<bool> {
    use rustix::fs::{IFlags, ioctl_getflags, statfs};
    use std::os::fd::AsFd;
    const BTRFS_SUPER_MAGIC: i128 = 0x9123_683e;
    let magic = i128::from(statfs(file.parent().unwrap()).unwrap().f_type);
    if magic != BTRFS_SUPER_MAGIC {
        return None;
    }
    let f = std::fs::File::open(file).unwrap();
    Some(ioctl_getflags(f.as_fd()).unwrap().contains(IFlags::NOCOW))
}
