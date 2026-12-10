//! zfs: the pool's capacity and fragmentation from `zpool list -Hp` (no root), and the space snapshots hold from
//! `zfs list -Hp -t snapshot`. A pool over 80 % full warns: ZFS slows down past it.

use std::path::Path;

use forseti::disk::{DiskNote, FsLevel, FsReading};

use super::{Ctx, Mount};

/// Adds zfs's findings to R: M's source is the dataset (`pool/dataset`).
pub fn read(m: &Mount, _path: &Path, ctx: &Ctx, r: &mut FsReading) {
    let pool = m.source.split('/').next().unwrap_or("");
    if pool.is_empty() {
        return;
    }
    let gib = |n: u64| n as f64 / forseti::disk::GIB as f64;
    let list = (ctx.tool)(
        "zpool",
        &[
            "list",
            "-Hp",
            "-o",
            "name,size,allocated,free,fragmentation,capacity",
            pool,
        ],
    );
    let mut size = r.total;
    if let Some(line) = list.as_deref().and_then(|t| t.lines().next()) {
        let f: Vec<&str> = line.split('\t').collect();
        if let [_, sz, _, _, frag, cap] = f[..] {
            size = sz.parse().unwrap_or(size);
            let cap: u64 = cap.trim().parse().unwrap_or(0);
            if cap > 80 {
                r.notes.push(DiskNote {
                    level: FsLevel::Warn,
                    text: format!("zfs pool {pool} is {cap} % full: ZFS slows down past 80 %"),
                    command: None,
                });
            } else {
                r.notes.push(DiskNote {
                    level: FsLevel::Ok,
                    text: format!(
                        "zfs pool {pool}: {cap} % full, {} % fragmented",
                        frag.trim()
                    ),
                    command: None,
                });
            }
        }
    }
    if let Some(t) = (ctx.tool)(
        "zfs",
        &["list", "-Hp", "-t", "snapshot", "-o", "used", "-r", pool],
    ) {
        let held: u64 = t.lines().filter_map(|l| l.trim().parse::<u64>().ok()).sum();
        if size > 0 && held.saturating_mul(10) > size {
            r.notes.push(DiskNote {
                level: FsLevel::Warn,
                text: format!("snapshots hold {:.1} GiB of pool {pool}", gib(held)),
                command: Some(format!(
                    "zfs list -t snapshot -o name,used -s used -r {pool}"
                )),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::fixture::*;
    use super::*;
    use forseti::disk::FsLevel;

    fn run(b: &saman::Blocking, zpool: &str, snaps: &str) -> FsReading {
        let d = tempfile::tempdir().unwrap();
        let roots = roots(d.path());
        let mounts =
            super::super::parse_mountinfo("50 1 0:60 / /tank/ci rw - zfs tank/ci rw,xattr,noacl\n");
        let mut m = Machine::new();
        m.statv = vec![("/tank".into(), statv(1000, 150))];
        m.tools.insert("zpool".into(), zpool.into());
        m.tools.insert("zfs".into(), snaps.into());
        let mut out = None;
        m.ctx(&roots, |ctx| {
            out = super::super::read(b, Path::new("/tank/ci/runner"), &mounts, ctx)
        });
        out.unwrap()
    }

    /// A `zpool list -Hp -o name,size,allocated,free,fragmentation,capacity` line: sizes in GiB, the rest as is.
    fn pool(size: u64, alloc: u64, frag: u64, cap: u64) -> String {
        format!(
            "tank\t{}\t{}\t{}\t{frag}\t{cap}\n",
            size * GIB,
            alloc * GIB,
            (size - alloc) * GIB
        )
    }

    /// [D] a pool over 80 % full warns.
    #[test]
    fn zfs_over_80_pct_warns() {
        saman::entry(|b| {
            let r = run(b, &pool(1000, 850, 30, 85), "");
            let n = r
                .notes
                .iter()
                .find(|n| n.level == FsLevel::Warn)
                .expect("a warning");
            assert!(
                n.text.contains("85 %") && n.text.contains("tank"),
                "{}",
                n.text
            );
            assert!(r.adapter);
            let calm = run(b, &pool(1000, 500, 5, 50), "");
            assert!(
                calm.notes.iter().all(|n| n.level == FsLevel::Ok),
                "{:?}",
                calm.notes
            );
        })
        .unwrap();
    }

    /// [D] snapshots holding over a tenth of the pool are reported, with the command to list them for the user.
    #[test]
    fn zfs_snapshots_holding_space_are_reported() {
        saman::entry(|b| {
            let r = run(
                b,
                &pool(1000, 500, 5, 50),
                &format!("{}\n{}\n", 60 * GIB, 70 * GIB),
            );
            let n = r
                .notes
                .iter()
                .find(|n| n.text.contains("snapshots"))
                .expect("a snapshot note");
            assert!(
                n.text.contains("130") || n.text.contains("snapshots hold"),
                "{}",
                n.text
            );
            assert!(
                n.command
                    .as_deref()
                    .is_some_and(|c| c.contains("zfs list -t snapshot"))
            );
        })
        .unwrap();
    }
}
