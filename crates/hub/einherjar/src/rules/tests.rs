//! test-pattern: D
use std::ffi::{OsStr, OsString};
use std::time::Duration;

use super::*;

fn sh(b: &saman::Blocking, dir: &Path, args: &[&str]) {
    let set = [
        ("GIT_CONFIG_NOSYSTEM", OsStr::new("1")),
        ("GIT_CONFIG_GLOBAL", OsStr::new("/dev/null")),
    ];
    let mut argv: Vec<OsString> = [
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@example.invalid",
        "-c",
        "init.defaultBranch=main",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "protocol.file.allow=always",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    argv.extend(args.iter().map(OsString::from));
    let spec = draugr::Spec {
        program: draugr::git::git_program(b).expect("a trusted git").path,
        args: argv,
        env: draugr::env::build(&["PATH"], &[], &set),
        cwd: Some(dir.to_path_buf()),
        stdin_null: true,
        pass_fds: Vec::new(),
        new_session: false,
    };
    let out = draugr::run(b, spec, Duration::from_secs(30)).expect("git runs");
    assert!(out.status.success(), "git {args:?} in {}", dir.display());
}

async fn git(dir: &Path, args: &[&str]) {
    let dir = dir.to_path_buf();
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    blocking(move |b| {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        sh(b, &dir, &args);
    })
    .await
    .unwrap();
}

/// A repository `alpha` with a commit, and a work store of its own.
struct World {
    _dir: tempfile::TempDir,
    base: PathBuf,
    alpha: PathBuf,
    writer: Writer,
}

async fn store(file: PathBuf) -> CoordDb {
    blocking(move |b| CoordDb::spawn(b, file)).await.unwrap()
}

async fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path().to_path_buf();
    let base = blocking(move |b| eitri::fs::canonicalize(b, at).unwrap())
        .await
        .unwrap();
    let alpha = base.join("alpha");
    eitri::fs::create_dir_all_async(&alpha).await.unwrap();
    git(&alpha, &["init", "-q"]).await;
    git(&alpha, &["commit", "-q", "--allow-empty", "-m", "first"]).await;
    let writer = Writer {
        db: store(base.join("work.db")).await,
        signals: Arc::default(),
    };
    World {
        _dir: dir,
        base,
        alpha,
        writer,
    }
}

fn listed() -> Listed {
    Arc::new(|_: &saman::Blocking, _: &Path| None)
}

async fn at(db: &CoordDb, folder: &Path) -> Bound {
    bound(db, folder).await.unwrap().expect("a checkout")
}

async fn yes(w: &World, folder: &Path, command: &str) {
    let here = at(&w.writer.db, folder).await;
    add(
        &w.writer,
        &crate::runner::user(),
        &here,
        command.into(),
        false,
        true,
        listed(),
    )
    .await
    .unwrap();
}

/// Whether a rule covers COMMAND in FOLDER.
async fn covered(db: &CoordDb, folder: &Path, command: &str) -> bool {
    let here = at(db, folder).await;
    let said = reading(db, &here, command.into(), true, listed())
        .await
        .unwrap();
    !said.parts.is_empty()
        && said
            .parts
            .iter()
            .all(|part| part.free || part.covered_by.is_some())
}

#[test]
fn a_rule_survives_a_restart() {
    saman::block_on_current(async {
        let w = world().await;
        assert!(!covered(&w.writer.db, &w.alpha, "cargo test").await);
        yes(&w, &w.alpha, "cargo test").await;
        assert!(covered(&w.writer.db, &w.alpha, "cargo test").await);
        let db = w.writer.db.clone();
        blocking(move |b| db.end(b)).await.unwrap();
        let again = store(w.base.join("work.db")).await;
        assert!(covered(&again, &w.alpha, "cargo test").await);
    });
}

#[test]
fn another_clone_asks_first() {
    saman::block_on_current(async {
        let w = world().await;
        yes(&w, &w.alpha, "cargo test").await;
        git(&w.base, &["clone", "-q", "alpha", "beta"]).await;
        let beta = w.base.join("beta");
        assert!(!covered(&w.writer.db, &beta, "cargo test").await);
        // a linked worktree of the checkout counts as the checkout
        git(
            &w.alpha,
            &["worktree", "add", "-q", "-b", "side", "../side"],
        )
        .await;
        assert!(covered(&w.writer.db, &w.base.join("side"), "cargo test").await);
    });
}

#[test]
fn a_worktree_that_does_not_point_back_asks() {
    saman::block_on_current(async {
        let w = world().await;
        yes(&w, &w.alpha, "cargo test").await;
        git(
            &w.alpha,
            &["worktree", "add", "-q", "-b", "side", "../side"],
        )
        .await;
        // a folder that names the worktree's record of the main checkout, which names another folder back
        let fake = w.base.join("fake");
        eitri::fs::create_dir_all_async(&fake).await.unwrap();
        let gitdir = format!(
            "gitdir: {}\n",
            w.alpha.join(".git/worktrees/side").display()
        );
        eitri::fs::write_async(fake.join(".git"), gitdir)
            .await
            .unwrap();
        assert!(!covered(&w.writer.db, &fake, "cargo test").await);
    });
}

#[test]
fn another_repository_at_the_same_path_asks() {
    saman::block_on_current(async {
        let w = world().await;
        yes(&w, &w.alpha, "cargo test").await;
        git(&w.base, &["clone", "-q", "alpha", "copy"]).await;
        eitri::fs::rename_async(&w.alpha, w.base.join("old"))
            .await
            .unwrap();
        eitri::fs::rename_async(w.base.join("copy"), &w.alpha)
            .await
            .unwrap();
        assert!(!covered(&w.writer.db, &w.alpha, "cargo test").await);
    });
}

#[test]
fn a_submodule_asks() {
    saman::block_on_current(async {
        let w = world().await;
        git(&w.base, &["clone", "-q", "alpha", "lib"]).await;
        let lib = w.base.join("lib");
        git(
            &w.alpha,
            &["submodule", "add", "-q", lib.to_str().unwrap(), "lib"],
        )
        .await;
        yes(&w, &w.alpha, "cargo test").await;
        assert!(!covered(&w.writer.db, &w.alpha.join("lib"), "cargo test").await);
        assert!(!covered(&w.writer.db, &w.alpha, "cd lib && cargo test").await);
    });
}

#[test]
fn a_tree_of_the_hub_counts_by_its_record() {
    saman::block_on_current(async {
        let w = world().await;
        yes(&w, &w.alpha, "cargo test").await;
        // a copy with a `.git` of its own, as the hub makes a worker's tree
        git(&w.base, &["clone", "-q", "alpha", "tree"]).await;
        let tree = w.base.join("tree");
        assert!(!covered(&w.writer.db, &tree, "cargo test").await);
        let base = norn::write::work::WorktreeBase {
            worktree: tree.display().to_string(),
            repo: w.alpha.display().to_string(),
            base_branch: None,
            base_commit: None,
            base_tree: None,
            at: 0.0,
        };
        let meta = urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "test");
        w.writer
            .db
            .write(meta, move |tx| norn::write::work::put_base(tx, base))
            .await
            .unwrap();
        assert!(covered(&w.writer.db, &tree, "cargo test").await);
    });
}

#[test]
fn an_unknown_form_is_no_rule() {
    saman::block_on_current(async {
        let w = world().await;
        let here = at(&w.writer.db, &w.alpha).await;
        let checkout = serde_json::to_value(&here.checkout).unwrap();
        let exact = serde_json::json!({"kind": "exact", "words": ["cargo", "test"]});
        let forms = [
            serde_json::json!({"rule": {"kind": "someday"}, "checkout": checkout, "at": 0.0}),
            serde_json::json!({"rule": exact, "checkout": checkout, "at": 0.0, "reach": "more"}),
        ];
        let project = here.project;
        w.writer
            .write(&crate::runner::user(), "agents/rules/add", move |tx| {
                for form in forms {
                    norn::grants::create_rule(tx, project, form, "x".into())?;
                }
                Ok(())
            })
            .await
            .unwrap();
        assert!(kept(&w.writer.db, &here).await.unwrap().is_empty());
        assert!(!covered(&w.writer.db, &w.alpha, "cargo test").await);
    });
}

#[test]
fn a_store_that_cannot_be_read_asks() {
    saman::block_on_current(async {
        let w = world().await;
        yes(&w, &w.alpha, "cargo test").await;
        let here = at(&w.writer.db, &w.alpha).await;
        let broken = w.base.join("broken.db");
        eitri::fs::write_async(&broken, "not a database, at all, not one".repeat(100))
            .await
            .unwrap();
        let db = store(broken).await;
        assert!(kept(&db, &here).await.is_err());
    });
}

#[test]
fn a_settled_card_makes_no_rule() {
    saman::block_on_current(async {
        let w = world().await;
        let here = at(&w.writer.db, &w.alpha).await;
        w.writer
            .write(&crate::runner::user(), "cards/settle", |tx| {
                let card = norn::write::cards::card_create(
                    tx,
                    norn::write::cards::NewCard {
                        job: None,
                        task: None,
                        kind: Some("ask".into()),
                        title: Some("cargo test".into()),
                        data: None,
                    },
                    0.0,
                )?;
                norn::write::cards::card_settle(tx, card, "always", 0.0)
            })
            .await
            .unwrap();
        assert!(kept(&w.writer.db, &here).await.unwrap().is_empty());
    });
}
