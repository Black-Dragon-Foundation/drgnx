//! A review package's test edits: what was changed in a test file after the red run is flagged; a test file that is
//! gone is flagged; a file that is no test is not listed.

use super::*;
use crate::pack::Pack;

fn pack() -> Pack {
    Pack {
        name: "p".into(),
        test_globs: vec!["test/*".into(), "*/tests.rs".into()],
        ..Pack::default()
    }
}

fn diff(path: &str, added: &[&str], removed: &[&str], deleted: bool) -> FileDiff {
    FileDiff {
        path: path.into(),
        added: added
            .iter()
            .enumerate()
            .map(|(i, l)| (i + 1, (*l).into()))
            .collect(),
        removed: removed.iter().map(|l| (*l).into()).collect(),
        deleted,
    }
}

#[test]
fn a_test_assertion_deleted_after_red_is_flagged_test_edit() {
    let d = [
        diff(
            "crates/x/src/tests.rs",
            &["    assert!(b());"],
            &["    assert_eq!(f(), 3);"],
            false,
        ),
        diff("crates/x/src/lib.rs", &["pub fn f() {}"], &[], false),
    ];
    assert_eq!(
        test_edits(&pack(), &d),
        vec![TestEdit {
            path: "crates/x/src/tests.rs".into(),
            deleted: false,
            removed: vec!["    assert_eq!(f(), 3);".into()],
            added: vec!["    assert!(b());".into()],
        }]
    );
}

#[test]
fn a_deleted_test_file_is_flagged() {
    let d = [diff(
        "test/conformance/a.rs",
        &[],
        &["fn t() {}", "}"],
        true,
    )];
    let got = test_edits(&pack(), &d);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].deleted);
    assert_eq!(got[0].path, "test/conformance/a.rs");
}

#[test]
fn a_test_change_before_red_is_not_listed() {
    // the diff from the red run's tree to the head holds only what came after: an empty one lists nothing, and a file
    // that is no test is never listed, whatever it removed
    assert!(test_edits(&pack(), &[]).is_empty());
    let d = [diff("src/main.rs", &[], &["old"], false)];
    assert!(test_edits(&pack(), &d).is_empty());
    let d = [diff("test/a.rs", &["new"], &[], false)];
    assert_eq!(
        test_edits(&pack(), &d).len(),
        1,
        "a test file's change is listed"
    );
}
