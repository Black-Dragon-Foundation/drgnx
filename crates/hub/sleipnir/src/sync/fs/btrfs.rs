//! btrfs: its allocation from sysfs (`/sys/fs/btrfs/<uuid>/allocation/{data,metadata,system}/`), the kernel's reclaim
//! counters and switches, no root. The levels and the notice are `forseti::disk`'s; the notice's command is for the
//! user to run, never the runner.

use std::path::{Path, PathBuf};

use forseti::disk::{Btrfs, FsReading};

use super::{Ctx, Mount};

/// The allocation of the btrfs whose device is DEV (a name under `/sys/class/block`), read under SYS
/// (`/sys`). None when no btrfs there lists the device, or when a device's size does not read. A file the kernel lacks
/// reads as unknown.
pub fn allocation(b: &saman::Blocking, sys: &Path, dev: &str) -> Option<Btrfs> {
    let fs = eitri::fs::read_dir(b, sys.join("fs/btrfs"))
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| eitri::fs::present(b, p.join("devices").join(dev)))?;
    let num = |p: PathBuf| -> Option<u64> {
        // a device in `devices/` is a link into `/sys/devices`
        eitri::fs::read_sys_to_string(b, sys, p)
            .ok()?
            .trim()
            .parse()
            .ok()
    };
    // the devices' sizes (512-byte sectors) less what every class holds on disk
    let devices: u64 = eitri::fs::read_dir(b, fs.join("devices"))
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| num(e.path().join("size")))
        .sum::<Option<u64>>()?
        * 512;
    let class = |c: &str, file: &str| num(fs.join("allocation").join(c).join(file));
    let held: u64 = ["data", "metadata", "system"]
        .iter()
        .filter_map(|c| class(c, "disk_total"))
        .sum();
    let reclaim = |file: &str| num(fs.join("allocation/data").join(file));
    Some(Btrfs {
        uuid: fs.file_name()?.to_string_lossy().into_owned(),
        unallocated: devices.saturating_sub(held),
        data_total: class("data", "total_bytes").unwrap_or(0),
        data_used: class("data", "bytes_used").unwrap_or(0),
        meta_total: class("metadata", "total_bytes").unwrap_or(0),
        meta_used: class("metadata", "bytes_used").unwrap_or(0),
        reclaim_count: reclaim("reclaim_count"),
        reclaim_bytes: reclaim("reclaim_bytes"),
        dynamic_reclaim: reclaim("dynamic_reclaim").map(|v| v != 0),
    })
}

/// Adds btrfs's readings and findings to R. The notice's reclaim stillness is the hub's to measure (it sees the
/// counters over time), so the adapter's notes are the state of the moment: unallocated space only.
pub fn read(b2: &saman::Blocking, m: &Mount, _path: &Path, ctx: &Ctx, r: &mut FsReading) {
    let Some(dev) = super::block_name(b2, &m.source).or_else(|| {
        Path::new(&m.source)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
    }) else {
        return;
    };
    let Some(b) = allocation(b2, &ctx.roots.sys, &dev) else {
        return;
    };
    if let Some(note) = forseti::disk::btrfs_notice(&b, &m.point, 0) {
        r.notes.push(note);
    }
    r.btrfs = Some(b);
}

#[cfg(test)]
mod tests {
    use super::super::fixture::*;
    use super::*;
    use forseti::disk::{FsLevel, GIB};

    /// Where the fixture's `dm-0` has its size.
    const SIZE: &str = "sys/devices/virtual/block/dm-0/size";

    /// A fixture btrfs on `dm-0`: a 1000 GiB device, 600 GiB of data chunks (200 used), 8 GiB of metadata (7 used),
    /// one GiB of system.
    fn tree(b: &saman::Blocking, dir: &Path, reclaim: bool) {
        let fsd = "sys/fs/btrfs/0f1e-uuid";
        put(b, dir, SIZE, &format!("{}\n", 1000 * GIB / 512));
        // the kernel's shape: a device of the file system is a link into `/sys/devices`
        eitri::fs::create_dir_all(b, dir.join(fsd).join("devices")).unwrap();
        eitri::fs::symlink(
            b,
            "../../../../devices/virtual/block/dm-0",
            dir.join(fsd).join("devices/dm-0"),
        )
        .unwrap();
        for (class, total, used, disk) in [
            ("data", 600, 200, 600),
            ("metadata", 8, 7, 16),
            ("system", 1, 0, 2),
        ] {
            let c = format!("{fsd}/allocation/{class}");
            put(
                b,
                dir,
                &format!("{c}/total_bytes"),
                &format!("{}\n", total * GIB),
            );
            put(
                b,
                dir,
                &format!("{c}/bytes_used"),
                &format!("{}\n", used * GIB),
            );
            put(
                b,
                dir,
                &format!("{c}/disk_total"),
                &format!("{}\n", disk * GIB),
            );
        }
        if reclaim {
            let c = format!("{fsd}/allocation/data");
            put(b, dir, &format!("{c}/reclaim_count"), "12\n");
            put(b, dir, &format!("{c}/reclaim_bytes"), "4096\n");
            put(b, dir, &format!("{c}/dynamic_reclaim"), "0\n");
        }
    }

    /// [D] btrfs's allocation from a fixture sysfs tree, no root: unallocated = devices less every class's
    /// `disk_total`; data and metadata sizes; the reclaim counters and the `dynamic_reclaim` switch.
    #[test]
    fn btrfs_readings_come_from_sysfs_without_root() {
        saman::entry(|b2| {
            let d = tempfile::tempdir().unwrap();
            tree(b2, d.path(), true);
            let b = allocation(b2, &d.path().join("sys"), "dm-0").expect("the btrfs on dm-0");
            assert_eq!(b.uuid, "0f1e-uuid");
            assert_eq!(b.unallocated, (1000 - 600 - 16 - 2) * GIB);
            assert_eq!((b.data_total, b.data_used), (600 * GIB, 200 * GIB));
            assert_eq!((b.meta_total, b.meta_used), (8 * GIB, 7 * GIB));
            assert_eq!(
                (b.reclaim_count, b.reclaim_bytes, b.dynamic_reclaim),
                (Some(12), Some(4096), Some(false))
            );
            assert!(allocation(b2, &d.path().join("sys"), "sdb").is_none());
        })
        .unwrap();
    }

    /// [D] a reclaim file the kernel lacks reads as unknown, never an error: the rest is still read.
    #[test]
    fn a_missing_reclaim_file_reads_unknown() {
        saman::entry(|b2| {
            let d = tempfile::tempdir().unwrap();
            tree(b2, d.path(), false);
            let b = allocation(b2, &d.path().join("sys"), "dm-0").unwrap();
            assert_eq!(
                (b.reclaim_count, b.reclaim_bytes, b.dynamic_reclaim),
                (None, None, None)
            );
            assert_eq!(b.data_total, 600 * GIB);
        })
        .unwrap();
    }

    /// [D] a device whose size does not read gives no btrfs reading: 0 bytes unallocated would be a false alarm.
    #[test]
    fn a_device_with_no_size_is_no_reading() {
        saman::entry(|b2| {
            let d = tempfile::tempdir().unwrap();
            tree(b2, d.path(), false);
            eitri::fs::remove_file(b2, d.path().join(SIZE)).unwrap();
            assert_eq!(allocation(b2, &d.path().join("sys"), "dm-0"), None);
        })
        .unwrap();
    }

    /// [D] the adapter reads the mount's device, fills `btrfs` and notes what is wrong, with the user's command and
    /// never one for the runner: 382 GiB unallocated is fine, a small disk's 6 GiB is an alarm.
    #[test]
    fn the_adapter_fills_the_btrfs_block_and_notes_a_low_disk() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            tree(b, d.path(), true);
            let roots = roots(d.path());
            let mounts =
                super::super::parse_mountinfo("40 22 0:35 / /srv rw - btrfs /dev/dm-0 rw\n");
            let mut m = Machine::new();
            m.statv = vec![("/srv".into(), statv(1000, 500))];
            m.ctx(&roots, |ctx| {
                let r = super::super::read(b, Path::new("/srv/runner"), &mounts, ctx).unwrap();
                assert!(r.adapter);
                assert_eq!(r.btrfs.as_ref().unwrap().unallocated, 382 * GIB);
                assert!(
                    r.notes.iter().all(|n| n.level == FsLevel::Ok) || r.notes.is_empty(),
                    "{:?}",
                    r.notes
                );
            });
            // shrink the device: 6 GiB unallocated
            put(b, d.path(), SIZE, &format!("{}\n", 624 * GIB / 512));
            m.ctx(&roots, |ctx| {
                let r = super::super::read(b, Path::new("/srv/runner"), &mounts, ctx).unwrap();
                let n = r
                    .notes
                    .iter()
                    .find(|n| n.level == FsLevel::Alarm)
                    .expect("an alarm note");
                assert!(n.text.contains("unallocated"), "{}", n.text);
                assert!(
                    r.notes
                        .iter()
                        .filter_map(|n| n.command.as_deref())
                        .all(|c| c.starts_with("sudo "))
                );
            });
        })
        .unwrap();
    }
}
