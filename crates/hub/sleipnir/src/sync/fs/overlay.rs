//! overlay (container storage): an overlay holds nothing of its own, so the filesystem its upper layer lives on is the
//! one checked ([`super::read`] follows [`underlying`]); the overlay itself is never measured a second time.

use std::path::PathBuf;

use super::Mount;

/// Where an overlay's data really is: its `upperdir=` option (else `workdir=`, which sits on the same filesystem).
pub fn underlying(m: &Mount) -> Option<PathBuf> {
    let opt = |key: &str| {
        m.options
            .split(',')
            .find_map(|o| o.strip_prefix(key))
            .filter(|v| !v.is_empty())
    };
    opt("upperdir=")
        .or_else(|| opt("workdir="))
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::super::fixture::*;
    use super::*;
    use std::path::Path;

    const OVERLAY: &str = "\
22 1 8:1 / / rw - ext4 /dev/sda1 rw\n\
40 22 0:35 / /srv rw - btrfs /dev/dm-0 rw\n\
70 22 0:80 / /merged rw - overlay overlay rw,lowerdir=/l1:/l2,upperdir=/srv/graph/u1/diff,workdir=/srv/graph/u1/work\n";

    /// [D] an overlay reads as the filesystem under its upper layer: the btrfs on `/srv`, once.
    #[test]
    fn overlay_checks_its_graph_roots_fs() {
        saman::entry(|b| {
            let mounts = super::super::parse_mountinfo(OVERLAY);
            assert_eq!(
                underlying(&mounts[2]),
                Some(PathBuf::from("/srv/graph/u1/diff"))
            );
            assert_eq!(underlying(&mounts[0]), None);
            let d = tempfile::tempdir().unwrap();
            let roots = roots(d.path());
            let mut m = Machine::new();
            m.statv = vec![
                ("/".into(), statv(100, 50)),
                ("/srv".into(), statv(900, 300)),
            ];
            m.ctx(&roots, |ctx| {
                let r = super::super::read(b, Path::new("/merged/app"), &mounts, ctx).unwrap();
                assert_eq!((r.mount.as_str(), r.fstype.as_str()), ("/srv", "btrfs"));
                assert_eq!(r.free, 300 * GIB);
                // the overlay and the btrfs under it are one reading
                let got = super::super::read_roots(
                    b,
                    &["/merged/app".into(), "/srv/runner".into()],
                    &mounts,
                    ctx,
                );
                assert_eq!(got.len(), 1, "{got:?}");
            });
        })
        .unwrap();
    }
}
