//! test-pattern: sandbox (D): a pool in a temp folder (`saman::entry`); the copy is by bytes (`plain_seed`), the facts are
//! what the borrow records of each folder it lends (`pick`, `seeded_from`, `borrow`).

use super::tests::{done, key, pool, staged};
use super::{Borrow, LeaseKind, Pick, Picked, Pool, PoolSlot, Role};

/// The choice (`select`) of a `Keep` borrow by STAGE of the share `objects`, made and not yet copied.
pub(super) fn pick_of(
    (b, p, k): (&saman::Blocking, &Pool, &PoolSlot),
    stage: &str,
    tree: &[(String, String)],
) -> Picked {
    let names = (stage, "objects", LeaseKind::Keep);
    p.select(b, p.share_facts(b), k, "w", names, tree).unwrap()
}

// [D] (cache design P4: `clippy` started from a compiled folder, 22.5 GB of output it never reads, and its cost record said
// "warm") A new folder copies a folder of its own share only. A stage with no share is its own share, and a stage whose
// share has no folder starts empty and records a cold borrow, whatever other folders the partition holds.
#[test]
fn a_new_folder_copies_a_folder_of_its_own_share_only_and_an_empty_one_is_cold() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 6);
        p.plain_seed = true;
        let k = key(Role::Author, None);
        let build = staged(b, &mut p, &k, "w", "compile");
        done(b, &mut p, build, "w");
        // `lint` writes metadata: the compiled folder is no seed for it
        let lint = staged(b, &mut p, &k, "w", "lint");
        assert_eq!(lint.pick, Pick::New);
        assert_eq!(
            lint.seeded_from, None,
            "a folder of another share is no seed"
        );
        assert_eq!(lint.borrow, Borrow::Cold, "it starts empty");
        done(b, &mut p, lint, "w");
        // a stage that names no share is its own share: it seeds from no other stage's folder
        let tool = staged(b, &mut p, &k, "w", "tool");
        assert_eq!((tool.pick, tool.seeded_from.as_deref()), (Pick::New, None));
        assert_eq!(tool.borrow, Borrow::Cold);
        // a stage of the compiled share still copies the build folder, and that borrow is warm
        done(b, &mut p, tool, "w");
        let suite = staged(b, &mut p, &k, "w", "suite");
        assert!(
            suite.seeded_from.is_some(),
            "the share's folder is the seed"
        );
        assert_eq!(suite.borrow, Borrow::Warm);
    })
    .unwrap();
}

// [D] A folder is warm when it holds a source record (a manifest) of its own share. A folder that a job did not finish has
// files and no record: the next borrow of its stage says cold, and the cost record says so.
#[test]
fn a_folder_with_files_and_no_source_record_is_a_cold_borrow() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 4);
        let k = key(Role::Author, None);
        let first = staged(b, &mut p, &k, "w", "compile");
        let n = first.n;
        p.release_unfinished(b, first, "w").unwrap();
        let again = staged(b, &mut p, &k, "w", "compile");
        assert_eq!((again.n, again.pick), (n, Pick::Stage), "its own folder");
        assert_eq!(
            again.borrow,
            Borrow::Cold,
            "files, and no record of the source they came from"
        );
        done(b, &mut p, again, "w");
        let third = staged(b, &mut p, &k, "w", "compile");
        assert_eq!(third.borrow, Borrow::Warm, "a finished job left the record");
    })
    .unwrap();
}
