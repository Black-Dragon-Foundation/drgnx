//! test-pattern: sandbox (D): a pool in a temp folder (`saman::entry`). The evidence rule of the output-folder review
//! (docs/specs/drgnx/2026-12-19-output-folder-life-review.md, 6.4): a release records a folder as built from a tree only
//! when the job wrote in it, so a job that wrote its output elsewhere leaves a folder that is never close and never warm.

use super::tests::{decl, key, pool, pruning, source, target, write};
use super::{Lease, Pick, Pool, Role, TrimDecl, read_meta};

/// A borrow of the folder of STAGE (share `objects`) on worktree `w`, with nothing written in it.
fn lent(b: &saman::Blocking, p: &mut Pool, stage: &str, rule: Option<TrimDecl>) -> Lease {
    let (src, tree) = source(b, &[("a.rs", "1")]);
    let want = match rule {
        Some(r) => decl("target", true, r),
        None => target(),
    };
    p.borrow_all(
        b,
        &[(key(Role::Author, None), want)],
        src.path(),
        ("w", stage, "objects"),
        &tree,
    )
    .unwrap()
    .remove(0)
}

fn tree() -> Vec<(String, String)> {
    vec![("a.rs".to_string(), "1".to_string())]
}

// [D] (the install-bundle runs of 2026-12-19: the tool wrote outside the folder, and the release recorded a build of the
// tree over an empty folder) A job that wrote nothing in its folder leaves no record of a source, whatever its verdict.
#[test]
fn a_job_that_wrote_nothing_leaves_no_record_of_a_build() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 2);
        let l = lent(b, &mut p, "compile", None);
        let dir = l.dir.clone();
        assert!(!p.release(b, l, "w", &tree()).unwrap(), "nothing built");
        assert!(
            read_meta(b, &dir).manifest.is_none(),
            "a folder with nothing the job wrote records no source"
        );
        // the control: a job that wrote a file records its tree
        let l = lent(b, &mut p, "compile", None);
        write(b, &l.path, "built", "object file");
        let dir = l.dir.clone();
        assert!(p.release(b, l, "w", &tree()).unwrap(), "a file is evidence");
        assert!(read_meta(b, &dir).manifest.is_some());
    })
    .unwrap();
}

// [D] The list the preset's prune rule names is written by the tool's shim at the start of every job: it is no evidence
// that the job built in the folder.
#[test]
fn the_used_list_alone_is_no_evidence_of_a_build() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 2);
        let l = lent(b, &mut p, "compile", Some(pruning()));
        write(b, &l.path, "used-units", "");
        let dir = l.dir.clone();
        assert!(!p.release(b, l, "w", &tree()).unwrap());
        assert!(read_meta(b, &dir).manifest.is_none());
        let l = lent(b, &mut p, "compile", Some(pruning()));
        write(b, &l.path, "used-units", "");
        write(b, &l.path, "debug/deps/libx-0123456789abcdef.rlib", "o");
        let dir = l.dir.clone();
        assert!(p.release(b, l, "w", &tree()).unwrap());
        assert!(read_meta(b, &dir).manifest.is_some());
    })
    .unwrap();
}

// [D] A stage whose own folder holds nothing built, and a folder of its share that a job built: the next borrow copies the
// share's folder. Before the rule, the empty folder claimed a build of the tree and was taken again, cold, every run.
#[test]
fn an_empty_own_folder_does_not_win_over_a_built_folder_of_its_share() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 4);
        p.plain_seed = true;
        // `compile` holds its folder while `suite` borrows: `suite` starts a folder of its own, empty
        let compile = lent(b, &mut p, "compile", None);
        let suite = lent(b, &mut p, "suite", None);
        let suite_n = suite.n;
        assert_eq!(suite.pick, Pick::New);
        // the suite's job wrote nothing in it; the compile job built
        p.release(b, suite, "w", &tree()).unwrap();
        write(b, &compile.path, "built", "object file");
        let compile_n = compile.n;
        p.release(b, compile, "w", &tree()).unwrap();
        let again = lent(b, &mut p, "suite", None);
        assert_ne!(again.n, suite_n, "the empty folder is not taken again");
        assert_eq!(again.pick, Pick::New);
        assert_eq!(
            again.seeded_from.as_deref(),
            Some(format!("o{compile_n}").as_str()),
            "it starts as a copy of the folder that was built"
        );
    })
    .unwrap();
}
