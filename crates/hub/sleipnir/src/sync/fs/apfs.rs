//! apfs (a macOS runner): the container's free and purgeable space from `diskutil info /`, and the local Time Machine
//! snapshots from `tmutil listlocalsnapshots /` (no root). Snapshots holding over a tenth of the container are
//! reported with the command that thins them, for the user to run.

use std::path::Path;

use forseti::disk::{DiskNote, FsLevel, FsReading};

use super::{Ctx, Mount};

/// Adds apfs's findings to R.
pub fn read(m: &Mount, _path: &Path, ctx: &Ctx, r: &mut FsReading) {
    let Some(info) = (ctx.tool)("diskutil", &["info", m.point.as_str()]) else {
        return;
    };
    let total = bytes_after(&info, "Container Total Space:").unwrap_or(r.total);
    let purgeable = bytes_after(&info, "Purgeable Space:").unwrap_or(0);
    let snaps = (ctx.tool)("tmutil", &["listlocalsnapshots", m.point.as_str()])
        .map(|t| t.lines().filter(|l| l.starts_with("com.apple.")).count())
        .unwrap_or(0);
    if snaps > 0 && purgeable.saturating_mul(10) > total {
        r.notes.push(DiskNote {
            level: FsLevel::Warn,
            text: format!(
                "{snaps} local snapshots hold {:.1} GB purgeable",
                purgeable as f64 / 1e9
            ),
            command: Some(format!(
                "tmutil thinlocalsnapshots {} {purgeable} 4",
                m.point
            )),
        });
    }
}

/// The bytes `diskutil info` gives for the line starting with LABEL (`Purgeable Space:  12.3 GB (12300000000 Bytes)`).
pub fn bytes_after(info: &str, label: &str) -> Option<u64> {
    let rest = info
        .lines()
        .find_map(|l| l.trim_start().strip_prefix(label))?;
    let (_, tail) = rest.split_once('(')?;
    tail.split_whitespace().next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::super::fixture::*;
    use super::*;
    use forseti::disk::FsLevel;

    const INFO: &str = "   Volume Name:               Macintosh HD\n\
   Container Total Space:     500.0 GB (500000000000 Bytes) (exactly 976562500 512-Byte-Units)\n\
   Container Free Space:      100.0 GB (100000000000 Bytes) (exactly 195312500 512-Byte-Units)\n\
   Purgeable Space:           60.0 GB (60000000000 Bytes)\n";

    fn run(b: &saman::Blocking, snaps: &str, purgeable: &str) -> FsReading {
        let d = tempfile::tempdir().unwrap();
        let roots = roots(d.path());
        let mounts = super::super::parse_mountinfo("1 0 0:1 / / rw - apfs /dev/disk3s1s1 rw\n");
        let mut m = Machine::new();
        m.statv = vec![("/".into(), statv(465, 90))];
        m.tools
            .insert("diskutil".into(), INFO.replace("60000000000", purgeable));
        m.tools.insert("tmutil".into(), snaps.into());
        let mut out = None;
        m.ctx(&roots, |ctx| {
            out = super::super::read(b, Path::new("/Users/x"), &mounts, ctx)
        });
        out.unwrap()
    }

    /// [D] the byte count in a `diskutil info` line.
    #[test]
    fn the_bytes_come_from_the_diskutil_line() {
        assert_eq!(
            bytes_after(INFO, "Container Free Space:"),
            Some(100_000_000_000)
        );
        assert_eq!(bytes_after(INFO, "Purgeable Space:"), Some(60_000_000_000));
        assert_eq!(bytes_after(INFO, "Nothing:"), None);
    }

    /// [D] local snapshots with purgeable space over a tenth of the container are reported, with the command to
    /// thin them; a few with little purgeable space are not.
    #[test]
    fn apfs_snapshots_holding_space_are_reported() {
        saman::entry(|b| {
        let snaps = "Snapshots for disk /:\ncom.apple.TimeMachine.2026-11-24-100000.local\ncom.apple.TimeMachine.2026-11-24-110000.local\n";
        let r = run(b, snaps, "60000000000");
        assert!(r.adapter);
        let n = r
            .notes
            .iter()
            .find(|n| n.text.contains("snapshots"))
            .expect("a snapshot note");
        assert_eq!(n.level, FsLevel::Warn);
        assert!(
            n.text.contains("2 local snapshots") && n.text.contains("60.0 GB"),
            "{}",
            n.text
        );
        assert!(
            n.command
                .as_deref()
                .is_some_and(|c| c.contains("tmutil thinlocalsnapshots")),
            "{n:?}"
        );
        let calm = run(b, snaps, "1000000000");
        assert!(
            calm.notes.iter().all(|n| n.level == FsLevel::Ok),
            "{:?}",
            calm.notes
        );
        let none = run(b, "Snapshots for disk /:\n", "60000000000");
        assert!(
            none.notes.iter().all(|n| n.level == FsLevel::Ok),
            "{:?}",
            none.notes
        );
    }).unwrap();
    }
}
