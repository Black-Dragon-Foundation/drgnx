//! Whether a runner's slot holds the tree the hub keyed (recorded keys, phase 1): the hub sends the digest of its
//! listing with a traced job ([`forseti::Derived::listing_digest`]); the runner computes the digest of its slot's files
//! after the checkout. A recording is made only when both are equal: a manifest must name files of the tree that the
//! hub's listing holds. A mismatch never stops the job; it only ends the recording.

use forseti::passkey::{self, TreeFile};
use forseti::recorded::NoTraceReason;

use super::Result;
use super::slot::{self, SlotPaths};

/// The reason that a recording must not be made, given the files of the slot and the digest the hub sent: none when
/// the job is not traced (no digest) or both digests are equal.
pub fn verdict(slot_files: &[TreeFile], hub_digest: Option<&str>) -> Option<NoTraceReason> {
    let want = hub_digest?;
    (passkey::listing_digest(slot_files) != want).then_some(NoTraceReason::ListingMismatch)
}

/// [`verdict`] over the files of slot P (what its index holds after `update`).
pub fn check(
    b2: &saman::Blocking,
    p: &SlotPaths,
    hub_digest: Option<&str>,
) -> Result<Option<NoTraceReason>> {
    if hub_digest.is_none() {
        return Ok(None);
    }
    Ok(verdict(&slot::tree_files(b2, p)?, hub_digest))
}

#[cfg(test)]
mod rk {
    use super::*;
    use crate::sync::capture;
    use crate::sync::slot::{Overlay, SlotFamily, paths, update};
    use crate::sync::testutil::{self, DirBlobs};
    use std::path::Path;

    fn family() -> SlotFamily {
        SlotFamily {
            project: "w".into(),
            trust: forseti::JobTrust::Private,
            toolchain: "t".into(),
            cone: String::new(),
            role: forseti::Role::Author,
        }
    }

    fn slot_at(b: &saman::Blocking, t: &Path, repo: &Path) -> SlotPaths {
        let p = paths(&t.join("runner"), &family(), 0);
        let i = capture::capture(b, repo, &[]).unwrap();
        let blobs = DirBlobs::of(b, &t.join("blobs"), repo, &i);
        update(
            b,
            &p,
            &repo.join(".git"),
            &i.commit,
            &Overlay::of(&i, &blobs),
        )
        .unwrap();
        p
    }

    // [D] pure (temp repo, real git): the slot's files carry git modes, and a hub digest of the same files holds
    #[test]
    fn a_slot_equal_to_the_hub_listing_has_no_reason() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (repo, _) = testutil::repo(b, t.path(), &[(b"a", b"a\n"), (b"d/b", b"b\n")]);
            let p = slot_at(b, t.path(), &repo);
            let files = slot::tree_files(b, &p).unwrap();
            assert_eq!(files.len(), 2);
            assert!(files.iter().all(|f| f.mode == Some(0o100644)), "{files:?}");
            let hub = passkey::listing_digest(&files);
            assert_eq!(check(b, &p, Some(&hub)).unwrap(), None);
            assert_eq!(
                check(b, &p, None).unwrap(),
                None,
                "an untraced job has no digest"
            );
        })
        .unwrap();
    }

    // [D] pure: a listing that differs (a file the hub lacks, another blob, another mode) gives `ListingMismatch`, and
    // the check never fails the job: it only returns the reason
    #[test]
    fn a_listing_mismatch_gives_untraced() {
        let slot_files = vec![
            TreeFile::new("a", 0o100644, "1"),
            TreeFile::new("d/b", 0o100755, "2"),
        ];
        let hub = passkey::listing_digest(&slot_files);
        assert_eq!(verdict(&slot_files, Some(&hub)), None);
        let mut extra = slot_files.clone();
        extra.push(TreeFile::new("extra", 0o100644, "3"));
        assert_eq!(
            verdict(&extra, Some(&hub)),
            Some(NoTraceReason::ListingMismatch)
        );
        let mut mode = slot_files.clone();
        mode[1].mode = Some(0o100644);
        assert_eq!(
            verdict(&mode, Some(&hub)),
            Some(NoTraceReason::ListingMismatch)
        );
        assert_eq!(
            verdict(&extra, None),
            None,
            "no digest: the job is not traced"
        );
    }
}
