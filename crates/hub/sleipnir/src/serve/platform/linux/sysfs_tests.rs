//! Linux's reads of a file system's own files: the mount table and btrfs's sysfs.

use crate::serve::platform::{mount_of, unallocated};
use std::path::Path;

/// [D] btrfs's unallocated bytes from sysfs: the devices' sizes (512-byte sectors) less each class's `disk_total`, for
/// the file system the runner folder's mount names (the longest mount point that holds it).
#[test]
fn btrfs_unallocated_is_read_from_sysfs() {
    saman::entry(|b| {
        let mountinfo = "22 1 0:21 / / rw - ext4 /dev/sda1 rw\n\
                     40 22 0:35 / /srv rw,relatime shared:1 - btrfs /dev/mapper/luks-1 rw\n";
        assert_eq!(
            mount_of(mountinfo, Path::new("/srv/runner")),
            Some(("btrfs".into(), "/dev/mapper/luks-1".into()))
        );
        assert_eq!(
            mount_of(mountinfo, Path::new("/var/x")),
            Some(("ext4".into(), "/dev/sda1".into()))
        );
        let t = tempfile::tempdir().unwrap();
        let fsd = t.path().join("0f1e-uuid");
        eitri::fs::create_dir_all(b, fsd.join("devices/dm-0")).unwrap();
        eitri::replace_file(
            b,
            std::path::Path::new(&fsd.join("devices/dm-0/size")),
            "2000\n".as_bytes(),
        )
        .unwrap();
        for (class, n) in [("data", 500_000), ("metadata", 20_000), ("system", 4000)] {
            eitri::fs::create_dir_all(b, fsd.join("allocation").join(class)).unwrap();
            eitri::replace_file(
                b,
                std::path::Path::new(&fsd.join("allocation").join(class).join("disk_total")),
                format!("{n}\n").as_bytes(),
            )
            .unwrap();
        }
        assert_eq!(unallocated(b, t.path(), "dm-0"), Some(2000 * 512 - 524_000));
        assert_eq!(unallocated(b, t.path(), "sdb"), None);
    })
    .unwrap();
}
