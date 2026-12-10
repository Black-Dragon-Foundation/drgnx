//! Network filesystems (NFS, SMB, 9p, virtiofs): `io_heavy` jobs never place there (`WaitReason::DiskNetwork`), and
//! the latency is shown.

use std::path::Path;

use forseti::disk::FsReading;

use super::{Ctx, Mount};

/// Whether TYPE is a network (or shared-folder) filesystem.
pub fn is_network(fstype: &str) -> bool {
    match fstype.strip_prefix("fuse.") {
        Some(fuse) => matches!(
            fuse,
            "sshfs" | "s3fs" | "rclone" | "gcsfuse" | "glusterfs" | "cephfs"
        ),
        None => matches!(
            fstype,
            "nfs"
                | "nfs4"
                | "cifs"
                | "smb3"
                | "smbfs"
                | "9p"
                | "virtiofs"
                | "ceph"
                | "glusterfs"
                | "afs"
                | "lustre"
                | "vboxsf"
                | "vmhgfs"
        ),
    }
}

/// Marks R as network storage.
pub fn read(_m: &Mount, _path: &Path, _ctx: &Ctx, r: &mut FsReading) {
    r.network = true;
}

#[cfg(test)]
mod tests {
    use super::super::fixture::*;
    use super::*;

    /// [D] the network types, and a `fuse.` one that names a network (sshfs); local ones are not.
    #[test]
    fn the_network_types_are_named() {
        for t in [
            "nfs",
            "nfs4",
            "cifs",
            "smb3",
            "9p",
            "virtiofs",
            "fuse.sshfs",
            "ceph",
            "glusterfs",
        ] {
            assert!(is_network(t), "{t}");
        }
        for t in ["ext4", "btrfs", "xfs", "tmpfs", "fuse.portal", "overlay"] {
            assert!(!is_network(t), "{t}");
        }
    }

    /// [D] a runner folder on NFS reads as network, which holds `io_heavy` jobs (`health().network`).
    #[test]
    fn io_heavy_never_places_on_a_network_fs() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let roots = roots(d.path());
            let mounts = super::super::parse_mountinfo(MOUNTINFO);
            let mut m = Machine::new();
            m.statv = vec![("/mnt/nas".into(), statv(2000, 900))];
            m.ctx(&roots, |ctx| {
                let r = super::super::read(b, Path::new("/mnt/nas/runner"), &mounts, ctx).unwrap();
                assert!(r.network && r.adapter);
                assert!(r.health().network);
            });
        })
        .unwrap();
    }
}
