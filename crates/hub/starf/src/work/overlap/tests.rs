//! The overlap forecast on a fixture repository shaped like 2026-11-27's: the split's Wave 3 branch and the runners'
//! lane A both edit `lib.rs`, `Cargo.lock` and `hub.md` now, and the split's Wave 4 will edit the settings the runners
//! lane edits now.
//! test-pattern: D (a temp repository and work.db; git through the hub's own process seam).

use super::*;
use stjorn::records::fixture::{Fix, fix};

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) -> String {
    let out = crate::proc::Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .output(b)
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn put(b: &saman::Blocking, dir: &Path, rel: &str, text: &str) {
    let p = dir.join(rel);
    eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
    eitri::fs::write(b, p, text).unwrap();
}

fn commit(b: &saman::Blocking, r: &Path, files: &[(&str, &str)]) {
    for (rel, text) in files {
        put(b, r, rel, text);
    }
    git(b, r, &["add", "-A"]);
    git(b, r, &["commit", "-q", "-m", "c"]);
}

const LIB: &str = "crates/hub/ratatoskr/src/lib.rs";
const SETTINGS: &str = "crates/hub/ratatoskr/src/settings/mod.rs";
const RUNNERS: &str = "crates/hub/leidangr/src/runners/q.rs";

/// The repository, on `rel/0.1.0`: `task/split-w3` changes lib.rs's code, the lock and hub.md; `task/runners-a` adds a
/// `mod` line to lib.rs and changes the lock, hub.md, the runners and the settings.
fn repo(b: &saman::Blocking, dir: &Path) -> PathBuf {
    let r = dir.join("repo");
    eitri::fs::create_dir_all(b, &r).unwrap();
    git(b, &r, &["init", "-q", "-b", "rel/0.1.0"]);
    commit(
        b,
        &r,
        &[
            (LIB, "mod a;\npub use a::x;\n"),
            ("Cargo.lock", "v1\n"),
            ("docs/develop/hub.md", "| m |\n"),
            (SETTINGS, "s\n"),
            (RUNNERS, "q\n"),
        ],
    );
    git(b, &r, &["checkout", "-q", "-b", "task/split-w3"]);
    commit(
        b,
        &r,
        &[
            (LIB, "mod a;\npub use eykt::x;\n"),
            ("Cargo.lock", "v2\n"),
            ("docs/develop/hub.md", "| m |\n| n |\n"),
            ("crates/hub/eykt/src/clock.rs", "c\n"),
        ],
    );
    git(b, &r, &["checkout", "-q", "rel/0.1.0"]);
    git(b, &r, &["checkout", "-q", "-b", "task/runners-a"]);
    commit(
        b,
        &r,
        &[
            (LIB, "mod a;\nmod runners;\npub use a::x;\n"),
            ("Cargo.lock", "v3\n"),
            ("docs/develop/hub.md", "| m |\n| r |\n"),
            (RUNNERS, "q2\n"),
            (SETTINGS, "s2\n"),
        ],
    );
    git(b, &r, &["checkout", "-q", "rel/0.1.0"]);
    r
}

/// The records' fixture and the repository in it, made on a blocking thread (the tests run on a runtime).
async fn fixed() -> (Fix, PathBuf) {
    let (f, r) = crate::clock::blocking(|b| {
        let f = fix(b);
        let r = repo(b, f._dir.path());
        (f, r)
    })
    .await
    .unwrap();
    f.start();
    (f, r)
}

/// [`put`] from a test on a runtime.
async fn put_on(dir: &Path, rel: &str, text: &str) {
    let p = dir.join(rel);
    eitri::fs::create_dir_all_async(p.parent().unwrap())
        .await
        .unwrap();
    eitri::fs::write_async(p, text).await.unwrap();
}

/// The split's plan: Wave 3's task is in review (its files are no future), Wave 4's settings task is still to do.
const SPLIT: &str = "# Split\n\n## Wave 3 — eykt\n\n### Task 1: eykt\n\n**Status:** review — built\n\n\
                     **Files:** modify `crates/hub/leidangr/src/runners/q.rs`\n\n- [x] x\n\n## Wave 4 — hattr\n\n\
                     ### Task 2: hattr\n\n**Files:** modify `crates/hub/ratatoskr/src/settings/mod.rs`\n\n- [ ] y\n";

/// The split plan, adopted: its head's id and Task 2's.
async fn split(f: &Fix) -> (String, String) {
    let p = f.root.join("docs/plans/drgnx/split.md");
    put_on(&f.root, "docs/plans/drgnx/split.md", SPLIT).await;
    let r = stjorn::records::adopt::adopt(
        f.mirrors.lane(),
        &f.db,
        &f.root,
        std::slice::from_ref(&p),
        false,
        false,
    )
    .await
    .unwrap();
    assert!(r.problems.is_empty(), "{r:?}");
    let file = p.to_string_lossy().into_owned();
    f.db.read(move |c| {
        let id = |sql: &str| -> Result<String, CoordError> {
            Ok(c.query_row(sql, [&file], |r| r.get(0))?)
        };
        Ok((
            id("select id from entity where kind = 'plan' and json_extract(data, '$.records.file') = ?1")?,
            id("select id from entity where kind = 'task' and json_extract(data, '$.number') = '2' \
                and json_extract(data, '$.records.file') = ?1")?,
        ))
    })
    .await
    .unwrap()
}

fn branch(r: &Path, name: &str) -> Side {
    Side::Branch {
        repo: r.to_path_buf(),
        name: name.into(),
    }
}

fn now(b: &str) -> Use {
    Use::Now { branch: b.into() }
}

/// Pattern D. The two branches share lib.rs (a conflict: the split's change is code, not a `mod` line), the lock and
/// hub.md (trivial) now; the split plan's Wave 4 shares the settings with the runners' branch.
#[test]
fn the_split_and_runners_fixture_overlap_matches_2026_11_27() {
    saman::block_on_current(async move {
        let (f, r) = fixed().await;
        let got = overlap(
            &f.db,
            branch(&r, "task/split-w3"),
            branch(&r, "task/runners-a"),
        )
        .await
        .unwrap();
        let rows: Vec<(&str, Verdict)> = got.iter().map(|s| (s.path.as_str(), s.verdict)).collect();
        assert_eq!(
            rows,
            [
                ("Cargo.lock", Verdict::Trivial),
                (LIB, Verdict::Conflict),
                ("docs/develop/hub.md", Verdict::Trivial),
            ]
        );
        assert!(
            got.iter()
                .all(|s| s.a == now("task/split-w3") && s.b == now("task/runners-a"))
        );
        let (plan, task2) = split(&f).await;
        let got = overlap(&f.db, Side::Plan(plan), branch(&r, "task/runners-a"))
            .await
            .unwrap();
        assert_eq!(
            got,
            [Shared {
                path: SETTINGS.into(),
                a: Use::Future { task: task2 },
                b: now("task/runners-a"),
                verdict: Verdict::Conflict,
            }]
        );
    })
}

/// Pattern D. A plan's future is its tasks still to do: Wave 4's open task is named with its path, Wave 3's task in
/// review is not, though the branch changes its file too.
#[test]
fn a_future_wave_file_is_reported_with_its_task() {
    saman::block_on_current(async move {
        let (f, r) = fixed().await;
        let (plan, task2) = split(&f).await;
        let got = overlap(&f.db, branch(&r, "task/runners-a"), Side::Plan(plan))
            .await
            .unwrap();
        let paths: Vec<&str> = got.iter().map(|s| s.path.as_str()).collect();
        assert_eq!(paths, [SETTINGS], "{got:?}");
        assert_eq!(got[0].b, Use::Future { task: task2 });
    })
}

/// Pattern D. The split's ledger moved the settings folder to hattr: the plan's task still names the old path, and is
/// compared at the new one, where a branch works now.
#[test]
fn a_moved_path_is_compared_after_the_move() {
    saman::block_on_current(async move {
        let (f, r) = fixed().await;
        let at = r.clone();
        crate::clock::blocking(move |b| {
            git(b, &at, &["checkout", "-q", "-b", "task/hattr"]);
            commit(b, &at, &[("crates/hub/hattr/src/mod.rs", "h\n")]);
            git(b, &at, &["checkout", "-q", "rel/0.1.0"]);
        })
        .await
        .unwrap();
        let (plan, _) = split(&f).await;
        let ledger = f.root.join("docs/plans/drgnx/split.ledger.md");
        put_on(
            &f.root,
            "docs/plans/drgnx/split.ledger.md",
            "# L\n\n## Wave 4 — hattr\n\n- Moved (`git mv`): `crates/hub/ratatoskr/src/settings/` -> `crates/hub/hattr/src/`.\n",
        )
        .await;
        let a = stjorn::records::adopt::adopt(
            f.mirrors.lane(),
            &f.db,
            &f.root,
            std::slice::from_ref(&ledger),
            false,
            true,
        )
        .await
        .unwrap();
        assert!(a.problems.is_empty(), "{a:?}");
        let got = overlap(&f.db, Side::Plan(plan), branch(&r, "task/hattr"))
            .await
            .unwrap();
        assert_eq!(
            got,
            [Shared {
                path: "crates/hub/hattr/src/mod.rs".into(),
                a: Use::Moved {
                    from: "crates/hub/ratatoskr/src/settings/".into(),
                    to: "crates/hub/hattr/src/".into(),
                    wave: "Wave 4".into(),
                },
                b: now("task/hattr"),
                verdict: Verdict::Conflict,
            }]
        );
    })
}
