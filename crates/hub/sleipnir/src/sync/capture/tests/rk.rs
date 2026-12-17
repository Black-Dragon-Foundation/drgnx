//! Recorded keys, phase 1: what `capture` stores for a link is the link's text, so the hub's blob id of the overlay
//! equals the slot's.

use super::*;

// [D] pure (temp repo, real git): a new symlink is captured as mode 120000 whose bytes are its target text
#[test]
fn a_symlink_is_captured_as_its_link_text() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let (repo, _) = testutil::repo(b, t.path(), &[(b"a", b"a\n")]);
        eitri::fs::symlink(b, "a", repo.join("ln")).unwrap();
        let i = capture(b, &repo, &[]).unwrap();
        let link = i
            .manifest
            .iter()
            .find(|e| e.path() == b"ln")
            .expect("the link is in the overlay");
        let (text, size) = hash(&b"a"[..]).unwrap();
        assert_eq!(
            link,
            &Entry::File {
                path: b"ln".to_vec(),
                mode: MODE_LINK,
                sha256: text,
                size,
            }
        );
    })
    .unwrap();
}
