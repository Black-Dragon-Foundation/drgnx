//! tmpfs: what is written there is memory, so its use is fed to the memory ladder and never to the disk guard.

use std::path::Path;

use forseti::disk::FsReading;

use super::{Ctx, Mount};

/// Marks R as memory.
pub fn read(_m: &Mount, _path: &Path, _ctx: &Ctx, r: &mut FsReading) {
    r.memory = true;
}

#[cfg(test)]
mod tests {
    use super::super::fixture::*;
    use super::*;
    use forseti::disk::FsLevel;
    use forseti::disk::policy::builtin;

    /// [D] a tmpfs is memory: flagged, its use is `total - free`, and the disk levels never judge it.
    #[test]
    fn tmpfs_counts_as_memory() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let roots = roots(d.path());
            let mounts = super::super::parse_mountinfo(MOUNTINFO);
            let mut m = Machine::new();
            m.statv = vec![("/dev/shm".into(), statv(16, 1))];
            m.ctx(&roots, |ctx| {
                let r = super::super::read(b, Path::new("/dev/shm/x"), &mounts, ctx).unwrap();
                assert!(r.memory && r.adapter);
                // nearly full, yet not a disk alarm
                let policy = builtin(r.total.max(1), forseti::MachineRole::Dedicated);
                assert_eq!(r.level(&policy), FsLevel::Ok);
            });
        })
        .unwrap();
    }
}
