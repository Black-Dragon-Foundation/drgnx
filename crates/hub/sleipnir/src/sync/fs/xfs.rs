//! xfs: a project quota shows as `statvfs` of the directory under it (the kernel reports the project's limit as the
//! size), so the limit is the directory's figures when they are smaller than the mount's. Inodes are a common reading.

use std::path::Path;

use forseti::disk::{DiskNote, FsLevel, FsReading};

use super::{Ctx, Mount};

/// Adds xfs's findings to R, the reading of PATH.
pub fn read(m: &Mount, path: &Path, ctx: &Ctx, r: &mut FsReading) {
    if !m
        .options
        .split(',')
        .any(|o| matches!(o, "prjquota" | "pquota" | "prjquota_enforce"))
    {
        return;
    }
    let Ok(dir) = (ctx.statv)(path) else {
        return;
    };
    if dir.total > 0 && dir.avail < r.free && dir.total < r.total {
        r.quota_free = Some(r.quota_free.map_or(dir.avail, |q| q.min(dir.avail)));
        r.notes.push(DiskNote {
            level: FsLevel::Ok,
            text: format!(
                "project quota on {}: {:.1} GiB of {:.1} GiB left",
                path.display(),
                dir.avail as f64 / forseti::disk::GIB as f64,
                dir.total as f64 / forseti::disk::GIB as f64
            ),
            command: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::super::fixture::*;
    use super::*;

    /// [D] under a project quota the directory's `statvfs` is the project's limit: the quota is the limit, the device's
    /// free space stays the free space.
    #[test]
    fn xfs_project_quota_is_the_limit() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let roots = roots(d.path());
            let mounts =
                super::super::parse_mountinfo("30 1 8:2 / /data rw - xfs /dev/sdb1 rw,prjquota\n");
            let mut m = Machine::new();
            m.statv = vec![
                ("/data".into(), statv(2000, 1500)),
                ("/data/runner".into(), statv(100, 25)), // the project's quota: 100 GiB, 25 left
            ];
            m.ctx(&roots, |ctx| {
                let r =
                    super::super::read(b, Path::new("/data/runner/slots"), &mounts, ctx).unwrap();
                assert_eq!(r.quota_free, Some(25 * GIB));
                assert_eq!(r.free, 1500 * GIB);
                assert_eq!(r.effective_free(), 25 * GIB);
                assert!(r.adapter);
                assert!(
                    r.notes.iter().any(|n| n.text.contains("project quota")),
                    "{:?}",
                    r.notes
                );
            });
            // no quota option: the directory's figures are the mount's
            let plain = super::super::parse_mountinfo("30 1 8:2 / /data rw - xfs /dev/sdb1 rw\n");
            m.ctx(&roots, |ctx| {
                let r =
                    super::super::read(b, Path::new("/data/runner/slots"), &plain, ctx).unwrap();
                assert_eq!(r.quota_free, None);
            });
        })
        .unwrap();
    }
}
