//! test-pattern: sandbox (D): a pool in a temp folder (`saman::entry`). The folder's one record is its register entry
//! (output-folder review, 6.1 and 6.3): a lend and a release change it through `Register::folder_event`, the tree a job built
//! from is a source record named by its digest, and no `meta.json` is written.

use super::tests::{key, pool, source, target, write};
use super::{Borrow, Pool, Role};
use crate::sync::register::Register;
use crate::sync::sources::{self, Source};
use forseti::disk::folder::{Content, Phase, Why};

fn lent(
    b: &saman::Blocking,
    p: &mut Pool,
) -> (super::Lease, tempfile::TempDir, Vec<(String, String)>) {
    let (src, tree) = source(b, &[("a.rs", "1")]);
    let l = p
        .borrow_all(
            b,
            &[(key(Role::Author, None), target())],
            src.path(),
            ("w", "compile", "objects"),
            &tree,
        )
        .unwrap()
        .remove(0);
    (l, src, tree)
}

// [D] The lend and the release are events of the register's record; the release names the source record by its digest; the
// source record holds the tree and the mtimes the job saw; no `meta.json` is written.
#[test]
fn a_lend_and_a_release_are_events_of_the_register_record() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 2);
        let (l, _src, tree) = lent(b, &mut p);
        let (id, dir, times) = (l.id.clone(), l.dir.clone(), l.times.clone());
        let f = Register::open(b, root.path()).unwrap().folder(&id).unwrap();
        assert_eq!(f.phase, Phase::Lent);
        assert_eq!(f.owner.stage, "compile");
        write(b, &l.path, "built", "object file");
        p.release(b, l, "w", &tree).unwrap();
        let f = Register::open(b, root.path()).unwrap().folder(&id).unwrap();
        assert_eq!(f.phase, Phase::Free);
        let Content::Built { source: digest } = f.content else {
            panic!("a job that wrote in it built it: {:?}", f.content)
        };
        let want = Source {
            manifest: tree.iter().cloned().collect(),
            times,
        };
        assert_eq!(sources::get(b, root.path(), &digest), Some(want));
        assert!(
            !eitri::fs::present(b, dir.join("meta.json")),
            "the register is the record"
        );
    })
    .unwrap();
}

// [D] (the manager's condition 3) A built folder whose source record is gone is unknown with a typed reason, in the
// register as well, and the next borrow is cold: never warm, never a panic.
#[test]
fn a_built_folder_whose_source_is_missing_is_unknown_and_cold() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 2);
        let (l, _src, tree) = lent(b, &mut p);
        let (id, dir) = (l.id.clone(), l.dir.clone());
        write(b, &l.path, "built", "object file");
        p.release(b, l, "w", &tree).unwrap();
        let reg = Register::open(b, root.path()).unwrap();
        let Content::Built { source } = reg.folder(&id).unwrap().content else {
            panic!("built")
        };
        eitri::fs::remove_file(b, sources::path_of(root.path(), &source)).unwrap();
        let f = p.folder_of(b, &dir);
        assert_eq!(
            f.content,
            Content::Unknown {
                why: Why::SourceLost
            }
        );
        let again = Register::open(b, root.path()).unwrap().folder(&id).unwrap();
        assert_eq!(
            again.content,
            Content::Unknown {
                why: Why::SourceLost
            }
        );
        let (l2, _s2, _t2) = lent(b, &mut p);
        assert_eq!(l2.borrow, Borrow::Cold);
    })
    .unwrap();
}

// [D] (output-folder review, test 4) A lent folder is `Held` in the register, so the plan never names it; its release,
// its unfinished end and a restart that finds no job give it back as `Kept`. The one writer of the record changes both.
#[test]
fn a_lent_folder_is_held_in_the_register() {
    saman::entry(|b| {
        use forseti::disk::state::ItemState;
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 2);
        let state_of = |id: &str| {
            Register::open(b, root.path())
                .unwrap()
                .states()
                .into_iter()
                .find(|(i, _)| i == id)
                .map(|(_, s)| s)
                .unwrap()
        };
        let (l, _src, tree) = lent(b, &mut p);
        let id = l.id.clone();
        assert!(
            matches!(state_of(&id), ItemState::Held { .. }),
            "lent: {:?}",
            state_of(&id)
        );
        write(b, &l.path, "built", "object file");
        p.release(b, l, "w", &tree).unwrap();
        assert!(
            matches!(state_of(&id), ItemState::Kept { .. }),
            "released: {:?}",
            state_of(&id)
        );
        let (l, _src, _tree) = lent(b, &mut p);
        assert!(matches!(state_of(&l.id), ItemState::Held { .. }));
        let id = l.id.clone();
        p.release_unfinished(b, l, "w").unwrap();
        assert!(
            matches!(state_of(&id), ItemState::Kept { .. }),
            "unfinished: {:?}",
            state_of(&id)
        );
    })
    .unwrap();
}
