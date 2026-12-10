//! bcachefs: the rebalance state its sysfs folder (`/sys/fs/bcachefs/<uuid>/`) shows, found by the member device
//! (`dev-N/block` links to it). A file the kernel lacks reads as unknown: the common readings stand.

use std::path::Path;

use forseti::disk::{DiskNote, FsLevel, FsReading};

use super::{Ctx, Mount};

/// Adds bcachefs's findings to R.
pub fn read(b: &saman::Blocking, m: &Mount, _path: &Path, ctx: &Ctx, r: &mut FsReading) {
    let Some(dev) = super::block_name(b, &m.source).or_else(|| {
        Path::new(&m.source)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
    }) else {
        return;
    };
    let Ok(fss) = eitri::fs::read_dir(b, ctx.roots.sys.join("fs/bcachefs")) else {
        return;
    };
    let is_member = |fs: &Path| {
        eitri::fs::read_dir(b, fs).is_ok_and(|d| {
            d.filter_map(|e| e.ok()).any(|e| {
                e.file_name().to_string_lossy().starts_with("dev-")
                    && eitri::fs::read_link(b, e.path().join("block"))
                        .ok()
                        .and_then(|t| t.file_name().map(|n| n.to_string_lossy() == dev))
                        .unwrap_or(false)
            })
        })
    };
    let Some(fs) = fss
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| is_member(p))
    else {
        return;
    };
    if let Ok(status) = eitri::read_string(
        b,
        std::path::Path::new(&fs.join("rebalance_status")),
        eitri::SMALL_FILE,
    ) {
        let lines: Vec<&str> = status
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        r.notes.push(DiskNote {
            level: FsLevel::Ok,
            text: format!("bcachefs rebalance: {}", lines.join("; ")),
            command: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::super::fixture::*;
    use super::*;

    /// [D] the member's folder is found by its `dev-N/block` link, and its rebalance state is noted; none on a
    /// kernel without the file.
    #[test]
    fn bcachefs_reports_its_rebalance_state() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let fs = d.path().join("sys/fs/bcachefs/aaaa-bbbb");
            eitri::fs::create_dir_all(b, fs.join("dev-0")).unwrap();
            eitri::fs::symlink(
                b,
                "../../../devices/pci0/nvme/nvme1n1",
                fs.join("dev-0/block"),
            )
            .unwrap();
            put(
                b,
                d.path(),
                "sys/fs/bcachefs/aaaa-bbbb/rebalance_status",
                "pending work:  12.0 GiB\nwaiting\n",
            );
            let roots = roots(d.path());
            let mounts =
                super::super::parse_mountinfo("60 1 0:70 / /pool rw - bcachefs /dev/nvme1n1 rw\n");
            let mut m = Machine::new();
            m.statv = vec![("/pool".into(), statv(500, 300))];
            m.ctx(&roots, |ctx| {
                let r = super::super::read(b, Path::new("/pool/x"), &mounts, ctx).unwrap();
                assert!(r.adapter);
                assert!(
                    r.notes
                        .iter()
                        .any(|n| n.text.contains("rebalance") && n.text.contains("12.0 GiB")),
                    "{:?}",
                    r.notes
                );
            });
            eitri::fs::remove_file(b, fs.join("rebalance_status")).unwrap();
            m.ctx(&roots, |ctx| {
                let r = super::super::read(b, Path::new("/pool/x"), &mounts, ctx).unwrap();
                assert!(r.adapter && r.notes.is_empty(), "{:?}", r.notes);
            });
        })
        .unwrap();
    }
}
