//! A touched tree's door works with no `git` on PATH: it is in-process (gix), and the cli door that a user tree gets
//! fails on every call here. The tree is made in the test's own process; the doors are tried in a child of this binary
//! whose environment has an empty folder as its `PATH` (a process never changes its own environment).
use hrafn::{Config, DoorKind, door, list};

#[path = "gitfx.rs"]
mod gitfx;
use gitfx::git;

/// The variables that only the child has: the tree and its two commits.
const TREE: &str = "HRAFN_NO_GIT_TREE";
const FIRST: &str = "HRAFN_NO_GIT_FIRST";
const SECOND: &str = "HRAFN_NO_GIT_SECOND";

#[test]
fn touched_tree_seeds_without_git_cli() {
    saman::entry(|b2| {
        if let (Some(tree), Some(c1), Some(c2)) =
            (stig::var_os(TREE), stig::var(FIRST), stig::var(SECOND))
        {
            doors_without_git(b2, std::path::Path::new(&tree), &c1, &c2);
            return;
        }
        assert_eq!(DoorKind::for_tree(true), DoorKind::Gix);
        assert_eq!(DoorKind::for_tree(false), DoorKind::Cli);
        assert_eq!(
            (DoorKind::Gix.as_str(), DoorKind::Cli.as_str()),
            ("gix", "cli")
        );
        assert_eq!(DoorKind::parse("gix"), Some(DoorKind::Gix));

        let t = tempfile::tempdir_in(eitri::fs::canonicalize(b2, std::env::temp_dir()).unwrap())
            .unwrap();
        let r = t.path();
        git(b2, r, &["init", "-q", "-b", "main"]);
        eitri::replace_file(b2, &r.join("a.rs"), b"fn a() {}\n").unwrap();
        eitri::replace_file(b2, &r.join("b.rs"), b"fn b() {}\n").unwrap();
        git(b2, r, &["add", "-A"]);
        git(b2, r, &["commit", "-q", "-m", "one"]);
        let c1 = git(b2, r, &["rev-parse", "HEAD"]);
        eitri::replace_file(b2, &r.join("b.rs"), b"fn b2() {}\n").unwrap();
        git(b2, r, &["commit", "-q", "-am", "two"]);
        let c2 = git(b2, r, &["rev-parse", "HEAD"]);
        eitri::replace_file(b2, &r.join("u.rs"), b"fn u() {}\n").unwrap();

        let empty = tempfile::tempdir().unwrap();
        let mut env: Vec<(std::ffi::OsString, std::ffi::OsString)> = vec![
            ("PATH".into(), empty.path().into()),
            (TREE.into(), r.into()),
            (FIRST.into(), c1.into()),
            (SECOND.into(), c2.into()),
        ];
        env.extend(stig::var_os(stig::HOME_VAR).map(|h| (stig::HOME_VAR.into(), h)));
        let spec = draugr::Spec {
            program: std::env::current_exe().expect("this test binary"),
            args: [
                "--exact",
                "touched_tree_seeds_without_git_cli",
                "--nocapture",
            ]
            .map(Into::into)
            .to_vec(),
            env,
            cwd: None,
            stdin_null: true,
            pass_fds: Vec::new(),
            new_session: false,
        };
        let out = draugr::run(b2, spec, std::time::Duration::from_secs(120)).unwrap();
        assert!(
            out.status.success(),
            "the doors, with no git on PATH, failed:\n{}{}",
            String::from_utf8_lossy(&out.stdout),
            out.stderr_text()
        );
    })
    .unwrap();
}

/// The doors on the tree R (commits C1, C2 and an untracked `u.rs`), in the child that has no `git` on `PATH`.
fn doors_without_git(b2: &saman::Blocking, r: &std::path::Path, c1: &str, c2: &str) {
    let cli = door(DoorKind::Cli);
    assert!(
        cli.head(b2, r).is_err(),
        "no git on PATH: the cli door fails"
    );

    let d = door(DoorKind::for_tree(true));
    assert_eq!(d.kind(), DoorKind::Gix);
    let h = d.head(b2, r);
    assert!(matches!(&h, Ok(h) if h.id.as_deref() == Some(c2)), "{h:?}");
    let ls = d.ls_tree(b2, r, c2);
    assert!(matches!(&ls, Ok(v) if v.len() == 2), "{ls:?}");
    let diff = d.tree_diff(b2, r, c1, c2);
    assert!(
        matches!(&diff, Ok(v) if v.len() == 1 && v[0].path == "b.rs"),
        "{diff:?}"
    );
    let st = d.stat_status(b2, r);
    assert!(matches!(&st, Ok(s) if s.untracked == ["u.rs"]), "{st:?}");
    let b = d.blobs(b2, r, &["u.rs".to_string()]);
    assert!(
        matches!(&b, Ok(v) if v.len() == 1 && !v[0].uncertain),
        "{b:?}"
    );
    let f = d.filtered(b2, r, &["u.rs".to_string()]);
    assert!(matches!(&f, Ok(v) if v.is_empty()), "{f:?}");
    // the fallback: the file list on the gix door's listing
    let l = list(b2, r, d.as_git(), &Config::default(), &|_, _| true);
    let paths: Vec<String> = l
        .map(|v| v.into_iter().map(|x| x.path).collect())
        .unwrap_or_default();
    assert_eq!(paths, ["a.rs", "b.rs", "u.rs"]);
}
