//! ext4 (and ext2/3): the kernel's error count and the lifetime writes from `/sys/fs/ext4/<dev>/`. The reserved blocks
//! are a common reading; `tune2fs -m` is named only when the user asks, never by default.

use std::path::Path;

use forseti::disk::{DiskNote, FsLevel, FsReading};

use super::{Ctx, Mount};

/// Adds ext4's findings to R.
pub fn read(b: &saman::Blocking, m: &Mount, _path: &Path, ctx: &Ctx, r: &mut FsReading) {
    let Some(dev) = super::block_name(b, &m.source).or_else(|| {
        Path::new(&m.source)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
    }) else {
        return;
    };
    let dir = ctx.roots.sys.join("fs/ext4").join(dev);
    let num = |f: &str| -> Option<u64> {
        eitri::read_string(b, std::path::Path::new(&dir.join(f)), eitri::SMALL_FILE)
            .ok()?
            .trim()
            .parse()
            .ok()
    };
    if let Some(n) = num("errors_count").filter(|n| *n > 0) {
        r.notes.push(DiskNote {
            level: FsLevel::Alarm,
            text: format!("ext4 on {}: the kernel counted {n} errors", m.point),
            command: None,
        });
    }
    if let Some(kb) = num("lifetime_write_kbytes") {
        r.notes.push(DiskNote {
            level: FsLevel::Ok,
            text: format!(
                "{:.1} GiB written over its life",
                kb as f64 / (1 << 20) as f64
            ),
            command: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::super::fixture::*;
    use super::*;
    use forseti::disk::FsLevel;

    fn run(b: &saman::Blocking, errors: &str) -> FsReading {
        let d = tempfile::tempdir().unwrap();
        put(b, d.path(), "sys/fs/ext4/sda1/errors_count", errors);
        put(
            b,
            d.path(),
            "sys/fs/ext4/sda1/lifetime_write_kbytes",
            "2097152\n",
        );
        let roots = roots(d.path());
        let mounts = super::super::parse_mountinfo(
            "22 1 8:1 / / rw - ext4 /dev/sda1 rw,errors=remount-ro\n",
        );
        let mut m = Machine::new();
        m.statv = vec![("/".into(), statv(900, 400))];
        let mut out = None;
        m.ctx(&roots, |ctx| {
            out = super::super::read(b, Path::new("/x"), &mounts, ctx)
        });
        out.unwrap()
    }

    /// [D] a non-zero `errors_count` is an alarm that names the count; zero is clean; the lifetime writes are noted.
    #[test]
    fn ext4_errors_count_alarms() {
        saman::entry(|b| {
            let bad = run(b, "3\n");
            let n = bad
                .notes
                .iter()
                .find(|n| n.level == FsLevel::Alarm)
                .expect("an alarm");
            assert!(n.text.contains("3 errors"), "{}", n.text);
            assert!(bad.adapter);
            let clean = run(b, "0\n");
            assert!(
                clean.notes.iter().all(|n| n.level == FsLevel::Ok),
                "{:?}",
                clean.notes
            );
            assert!(
                clean
                    .notes
                    .iter()
                    .any(|n| n.text.contains("2.0 GiB written")),
                "{:?}",
                clean.notes
            );
            // never advice to change the reserved blocks unasked
            assert!(clean.notes.iter().all(|n| n.command.is_none()));
        })
        .unwrap();
    }
}
