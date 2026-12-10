//! f2fs: its garbage collector's state from `/sys/fs/f2fs/<dev>/` (`free_segments`, `dirty_segments`): a log-structured
//! disk with more dirty segments than free ones is cleaning slower than it is filled.

use std::path::Path;

use forseti::disk::{DiskNote, FsLevel, FsReading};

use super::{Ctx, Mount};

/// Adds f2fs's findings to R.
pub fn read(b: &saman::Blocking, m: &Mount, _path: &Path, ctx: &Ctx, r: &mut FsReading) {
    let Some(dev) = super::block_name(b, &m.source).or_else(|| {
        Path::new(&m.source)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
    }) else {
        return;
    };
    let dir = ctx.roots.sys.join("fs/f2fs").join(dev);
    let num = |f: &str| -> Option<u64> {
        eitri::read_string(b, std::path::Path::new(&dir.join(f)), eitri::SMALL_FILE)
            .ok()?
            .trim()
            .parse()
            .ok()
    };
    if let (Some(free), Some(dirty)) = (num("free_segments"), num("dirty_segments")) {
        r.notes.push(DiskNote {
            level: if dirty > free {
                FsLevel::Warn
            } else {
                FsLevel::Ok
            },
            text: format!("f2fs: {dirty} dirty segments, {free} free"),
            command: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::super::fixture::*;
    use super::*;
    use forseti::disk::FsLevel;

    fn run(b: &saman::Blocking, free: &str, dirty: &str) -> FsReading {
        let d = tempfile::tempdir().unwrap();
        put(b, d.path(), "sys/fs/f2fs/mmcblk0p2/free_segments", free);
        put(b, d.path(), "sys/fs/f2fs/mmcblk0p2/dirty_segments", dirty);
        let roots = roots(d.path());
        let mounts =
            super::super::parse_mountinfo("61 1 179:2 / /data rw - f2fs /dev/mmcblk0p2 rw\n");
        let mut m = Machine::new();
        m.statv = vec![("/data".into(), statv(100, 60))];
        let mut out = None;
        m.ctx(&roots, |ctx| {
            out = super::super::read(b, Path::new("/data/x"), &mounts, ctx)
        });
        out.unwrap()
    }

    /// [D] more dirty segments than free ones warns; fewer is clean; the counts are noted either way.
    #[test]
    fn f2fs_warns_when_dirty_segments_outnumber_free_ones() {
        saman::entry(|b| {
            let r = run(b, "100\n", "400\n");
            assert!(r.adapter);
            assert!(
                r.notes
                    .iter()
                    .any(|n| n.level == FsLevel::Warn && n.text.contains("400 dirty")),
                "{:?}",
                r.notes
            );
            let calm = run(b, "900\n", "400\n");
            assert!(
                calm.notes.iter().all(|n| n.level == FsLevel::Ok),
                "{:?}",
                calm.notes
            );
        })
        .unwrap();
    }
}
