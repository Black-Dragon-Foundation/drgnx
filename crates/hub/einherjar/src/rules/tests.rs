//! test-pattern: D
use std::ffi::{OsStr, OsString};
use std::time::Duration;

use runstav::methods::agents::RuleCard;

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

async fn yes(w: &World, folder: &Path, command: &str) -> Vec<String> {
    let here = at(&w.writer.db, folder).await;
    add(
        &w.writer,
        &crate::runner::user(),
        &here,
        command.into(),
        (false, None),
        (true, Reach::Reads),
        listed(),
    )
    .await
    .unwrap()
}

/// The list of the checkout.
async fn shown(w: &World) -> runstav::methods::agents::RuleList {
    let here = at(&w.writer.db, &w.alpha).await;
    let rules = kept(&w.writer.db, &here).await.unwrap();
    blocking(move |b| list::listed(b, &here, rules, (true, Reach::Reads), &listed()))
        .await
        .unwrap()
}

/// Whether a rule covers COMMAND in FOLDER.
async fn covered(db: &CoordDb, folder: &Path, command: &str) -> bool {
    let here = at(db, folder).await;
    let said = reading(db, &here, command.into(), (true, Reach::Reads), listed())
        .await
        .unwrap();
    !said.parts.is_empty()
        && said
            .parts
            .iter()
            .all(|part| part.free || part.covered_by.is_some())
}

async fn put(path: &Path, text: &str) {
    if let Some(folder) = path.parent() {
        eitri::fs::create_dir_all_async(folder).await.unwrap();
    }
    eitri::fs::write_async(path, text).await.unwrap();
}

/// The rules that answer a change of the files NAMES of the checkout FOLDER.
async fn changes(db: &CoordDb, folder: &Path, names: &[&str], moves: bool) -> bool {
    let here = at(db, folder).await;
    let paths = names
        .iter()
        .map(|n| folder.join(n).display().to_string())
        .collect();
    answers_change(db, &here, (paths, moves), Reach::Reads, listed())
        .await
        .unwrap()
        .is_some()
}

async fn allow_files(w: &World, path: &str) -> Result<(), Error> {
    let here = at(&w.writer.db, &w.alpha).await;
    add_files(
        &w.writer,
        &crate::runner::user(),
        &here,
        path.into(),
        Reach::Reads,
        listed(),
        None,
    )
    .await
    .map(|_| ())
}

/// The card of COMMAND asked in FOLDER.
async fn card_of(w: &World, folder: &Path, command: &str) -> RuleCard {
    let here = at(&w.writer.db, folder).await;
    let rules = kept_anywhere(&w.writer.db, &here).await.unwrap();
    let command = command.to_owned();
    blocking(move |b| {
        let rules = card::Rules::part(rules, &here);
        card::of_command(b, &here, &command, (true, Reach::Reads), &listed(), &rules)
    })
    .await
    .unwrap()
}

#[test]
fn the_card_says_all_that_the_rule_lets_through() {
    saman::block_on_current(async {
        let w = world().await;
        let card = card_of(&w, &w.alpha, "cargo test -p norn grants").await;
        assert_eq!(card.off, None);
        assert_eq!(card.rules.len(), 1);
        assert_eq!(card.rules[0].title, "cargo test");
        let covers = card.rules[0].covers.join("\n");
        assert!(
            covers.starts_with("Can change: any package, any test, any feature, any number."),
            "{covers}"
        );
        assert!(!covers.contains("These words stay"), "{covers}");
        assert!(covers.contains("Flags: -p "), "{covers}");
        assert!(covers.contains("; behind --: --exact "), "{covers}");
        assert!(card.runs);
        assert!(covers.contains("--no-default-features"), "{covers}");
        assert!(covers.contains(&w.alpha.display().to_string()), "{covers}");
        assert_eq!(
            card.only_this[0],
            "Only these words: cargo test -p norn grants."
        );
        // the yes to the card gives what it said
        yes(&w, &w.alpha, "cargo test -p norn grants").await;
        assert!(covered(&w.writer.db, &w.alpha, "cargo test --release skra").await);
        assert!(!covered(&w.writer.db, &w.alpha, "cargo test --config x=1").await);
    });
}

#[test]
fn the_card_names_the_file_that_changed_since_the_yes() {
    saman::block_on_current(async {
        let w = world().await;
        let makefile = w.alpha.join("Makefile");
        put(&makefile, "test:\n\ttrue\n").await;
        yes(&w, &w.alpha, "make test").await;
        put(&makefile, "test:\n\tfalse\n").await;
        let card = card_of(&w, &w.alpha, "make test").await;
        assert_eq!(
            card.before.as_deref(),
            Some(
                "You allow \u{201c}make test\u{201d} in this project, but Makefile changed since your yes."
            )
        );
        assert!(
            card.notes
                .iter()
                .any(|n| n.starts_with("It runs what Makefile says."))
        );
    });
}

#[test]
fn the_card_of_another_copy_asks_for_this_copy() {
    saman::block_on_current(async {
        let w = world().await;
        // two clones of one address are one project
        let address = "https://example.invalid/alpha.git";
        git(&w.alpha, &["remote", "add", "origin", address]).await;
        yes(&w, &w.alpha, "cargo test").await;
        git(&w.base, &["clone", "-q", "alpha", "beta"]).await;
        let beta = w.base.join("beta");
        git(&beta, &["remote", "set-url", "origin", address]).await;
        let card = card_of(&w, &beta, "cargo test").await;
        assert_eq!(
            card.before.as_deref(),
            Some("You allow this in beta. Also in this copy?")
        );
        assert_eq!(card.rules.len(), 1);
    });
}

#[test]
fn the_card_of_what_drgnx_cannot_read_gives_no_rule() {
    saman::block_on_current(async {
        let w = world().await;
        for command in ["cargo test $(cat tests.txt)", "cargo test && git push"] {
            let card = card_of(&w, &w.alpha, command).await;
            assert!(card.off.is_some(), "{command}");
            assert!(card.rules.is_empty(), "{command}");
        }
    });
}

#[test]
fn the_card_of_a_change_offers_the_file_and_its_folders() {
    saman::block_on_current(async {
        let w = world().await;
        put(&w.alpha.join("docs/guide/protocol.md"), "x\n").await;
        let here = at(&w.writer.db, &w.alpha).await;
        let paths = vec![w.alpha.join("docs/guide/protocol.md").display().to_string()];
        let card = blocking(move |b| {
            let rules = card::Rules::default();
            card::of_change(b, &here, (&paths, false), Reach::Reads, &listed(), &rules)
        })
        .await
        .unwrap();
        let labels: Vec<&str> = card.places.iter().map(|p| p.label.as_str()).collect();
        assert_eq!(labels, ["This file", "docs/guide/", "docs/"]);
        assert_eq!(card.place, 1);
        assert_eq!(card.places[1].path, "docs/guide");
        assert_eq!(
            card.places[1].covers[0],
            "Changes of all files in docs/guide/ and below."
        );
    });
}

#[test]
fn a_removed_rule_asks_at_once() {
    saman::block_on_current(async {
        let w = world().await;
        yes(&w, &w.alpha, "cargo test").await;
        let here = at(&w.writer.db, &w.alpha).await;
        let rules = kept(&w.writer.db, &here).await.unwrap();
        let id = rules[0].id.clone();
        assert!(remove(&w.writer, &crate::runner::user(), id).await.unwrap());
        assert!(!covered(&w.writer.db, &w.alpha, "cargo test").await);
    });
}

#[test]
fn a_changed_makefile_asks() {
    saman::block_on_current(async {
        let w = world().await;
        let makefile = w.alpha.join("Makefile");
        put(&makefile, "test:\n\ttrue\n").await;
        yes(&w, &w.alpha, "make test").await;
        assert!(covered(&w.writer.db, &w.alpha, "make test").await);
        put(&makefile, "test:\n\tfalse\n").await;
        assert!(!covered(&w.writer.db, &w.alpha, "make test").await);
    });
}

#[test]
fn a_new_gnumakefile_asks() {
    saman::block_on_current(async {
        let w = world().await;
        put(&w.alpha.join("Makefile"), "test:\n\ttrue\n").await;
        yes(&w, &w.alpha, "make test").await;
        put(&w.alpha.join("GNUmakefile"), "test:\n\tfalse\n").await;
        assert!(!covered(&w.writer.db, &w.alpha, "make test").await);
    });
}

#[test]
fn a_make_file_with_an_include_gets_no_rule() {
    saman::block_on_current(async {
        let w = world().await;
        put(&w.alpha.join("Makefile"), "include more.mk\ntest:\n").await;
        let here = at(&w.writer.db, &w.alpha).await;
        let said = reading(
            &w.writer.db,
            &here,
            "make test".into(),
            (true, Reach::Reads),
            listed(),
        )
        .await
        .unwrap();
        assert_eq!(said.parts[0].why, Some(NoRule::Behind));
        assert!(said.parts[0].proposal.is_none());
    });
}

#[test]
fn a_changed_pretest_or_npmrc_asks() {
    saman::block_on_current(async {
        let w = world().await;
        let package = w.alpha.join("package.json");
        put(&package, r#"{"scripts":{"test":"jest"}}"#).await;
        yes(&w, &w.alpha, "npm test").await;
        assert!(covered(&w.writer.db, &w.alpha, "npm test").await);
        put(&package, r#"{"scripts":{"pretest":"x","test":"jest"}}"#).await;
        assert!(!covered(&w.writer.db, &w.alpha, "npm test").await);
        put(&package, r#"{"scripts":{"test":"jest"}}"#).await;
        put(&w.alpha.join(".npmrc"), "script-shell=./sh\n").await;
        assert!(!covered(&w.writer.db, &w.alpha, "npm test").await);
    });
}

#[test]
fn a_changed_script_behind_an_interpreter_asks() {
    saman::block_on_current(async {
        let w = world().await;
        let script = w.alpha.join("tools/gen.py");
        put(&script, "print(1)\n").await;
        yes(&w, &w.alpha, "python3 tools/gen.py").await;
        assert!(covered(&w.writer.db, &w.alpha, "python3 tools/gen.py").await);
        put(&script, "print(2)\n").await;
        assert!(!covered(&w.writer.db, &w.alpha, "python3 tools/gen.py").await);
    });
}

#[test]
fn a_file_that_changes_under_the_card_makes_a_new_card() {
    saman::block_on_current(async {
        let w = world().await;
        let makefile = w.alpha.join("Makefile");
        put(&makefile, "test:\n\ttrue\n").await;
        let here = at(&w.writer.db, &w.alpha).await;
        let as_session = (true, Reach::Reads);
        let card = reading(
            &w.writer.db,
            &here,
            "make test".into(),
            as_session,
            listed(),
        )
        .await
        .unwrap()
        .seen();
        put(&makefile, "test:\n\tfalse\n").await;
        let refused = add(
            &w.writer,
            &crate::runner::user(),
            &here,
            "make test".into(),
            (false, Some(card)),
            as_session,
            listed(),
        )
        .await;
        assert!(refused.is_err());
        assert!(!covered(&w.writer.db, &w.alpha, "make test").await);
    });
}

#[test]
fn what_the_list_says_is_what_the_check_does() {
    saman::block_on_current(async {
        let w = world().await;
        yes(&w, &w.alpha, "cargo test").await;
        let list = shown(&w).await;
        let [rule] = list.rules.as_slice() else {
            panic!("one rule: {list:?}");
        };
        assert_eq!(rule.chips, ["cargo test"]);
        assert!(rule.holes.contains(&"any package".to_owned()), "{rule:?}");
        assert!(!rule.also_runs.is_empty() && !rule.still_asks.is_empty());
        for command in &rule.also_runs {
            assert!(covered(&w.writer.db, &w.alpha, command).await, "{command}");
        }
        for command in &rule.still_asks {
            assert!(!covered(&w.writer.db, &w.alpha, command).await, "{command}");
        }
        let card = card_of(&w, &w.alpha, "cargo check").await;
        assert_eq!(card.rules[0].also_runs.len(), 1, "{card:?}");
        assert_eq!(card.rules[0].still_asks.len(), 1, "{card:?}");
    });
}

#[test]
fn a_program_alone_is_too_wide() {
    saman::block_on_current(async {
        let w = world().await;
        let here = at(&w.writer.db, &w.alpha).await;
        let refused = add(
            &w.writer,
            &crate::runner::user(),
            &here,
            "git".into(),
            (false, None),
            (true, Reach::Reads),
            listed(),
        )
        .await;
        assert!(refused.is_err());
        let said = reading(
            &w.writer.db,
            &here,
            "git".into(),
            (true, Reach::Reads),
            listed(),
        )
        .await
        .unwrap();
        let wide =
            blocking(move |b| list::too_wide(b, &here, &said, (true, Reach::Reads), &listed()))
                .await
                .unwrap()
                .expect("too wide");
        assert_eq!(wide.program, "git");
        assert_eq!(wide.kinds.len(), 2);
        for kind in &wide.kinds {
            yes(&w, &w.alpha, &kind.command).await;
        }
        assert!(!covered(&w.writer.db, &w.alpha, "git push").await);
    });
}

#[test]
fn another_width_takes_the_place_of_the_rule() {
    saman::block_on_current(async {
        let w = world().await;
        let old = yes(&w, &w.alpha, "cargo test").await.remove(0);
        let here = at(&w.writer.db, &w.alpha).await;
        let new = change(
            &w.writer,
            &crate::runner::user(),
            &here,
            old.clone(),
            true,
            true,
            listed(),
        )
        .await
        .unwrap();
        assert_eq!(shown(&w).await.rules.len(), 1);
        assert!(covered(&w.writer.db, &w.alpha, "cargo test").await);
        assert!(!covered(&w.writer.db, &w.alpha, "cargo test -p core").await);
        // the old one is gone: a second choice from it changes nothing
        let refused = change(
            &w.writer,
            &crate::runner::user(),
            &here,
            old,
            false,
            true,
            listed(),
        )
        .await;
        assert!(refused.is_err());
        assert_eq!(shown(&w).await.rules[0].id, new[0]);
    });
}

#[test]
fn a_removed_rule_comes_back_only_while_its_files_stand() {
    saman::block_on_current(async {
        let w = world().await;
        let makefile = w.alpha.join("Makefile");
        put(&makefile, "test:\n\ttrue\n").await;
        let id = yes(&w, &w.alpha, "make test").await.remove(0);
        let user = crate::runner::user();
        assert!(remove(&w.writer, &user, id.clone()).await.unwrap());
        put(&makefile, "test:\n\tfalse\n").await;
        assert!(restore(&w.writer, &user, id.clone()).await.is_err());
        assert!(shown(&w).await.rules.is_empty());
        put(&makefile, "test:\n\ttrue\n").await;
        assert!(restore(&w.writer, &user, id.clone()).await.unwrap());
        assert!(covered(&w.writer.db, &w.alpha, "make test").await);
        // once only
        assert!(!restore(&w.writer, &user, id).await.unwrap());
        assert_eq!(shown(&w).await.rules.len(), 1);
    });
}

#[test]
fn a_nested_repository_asks() {
    saman::block_on_current(async {
        let w = world().await;
        yes(&w, &w.alpha, "cargo test").await;
        yes(&w, &w.alpha, "git status").await;
        let inner = w.alpha.join("inner");
        eitri::fs::create_dir_all_async(&inner).await.unwrap();
        git(&inner, &["init", "-q"]).await;
        assert!(!covered(&w.writer.db, &w.alpha, "cd inner && cargo test").await);
        assert!(!covered(&w.writer.db, &w.alpha, "cd inner && git status").await);
    });
}

#[test]
fn a_session_with_more_reach_asks() {
    saman::block_on_current(async {
        let w = world().await;
        yes(&w, &w.alpha, "cargo test").await;
        let here = at(&w.writer.db, &w.alpha).await;
        let said = reading(
            &w.writer.db,
            &here,
            "cargo test".into(),
            (true, Reach::Writes),
            listed(),
        )
        .await
        .unwrap();
        assert_eq!(said.answered_by(), None);
    });
}

#[test]
fn the_strictest_part_decides() {
    saman::block_on_current(async {
        let w = world().await;
        yes(&w, &w.alpha, "cargo test").await;
        let here = at(&w.writer.db, &w.alpha).await;
        for (command, answered) in [
            ("cargo test 2>&1 | tail -20", true),
            ("cargo test && git push", false),
            ("cargo test && cargo run", false),
            ("cargo test $(cat x)", false),
        ] {
            let said = reading(
                &w.writer.db,
                &here,
                command.into(),
                (true, Reach::Reads),
                listed(),
            )
            .await
            .unwrap();
            assert_eq!(said.answered_by().is_some(), answered, "{command}");
        }
    });
}

#[test]
fn a_file_rule_never_covers_a_file_that_starts_programs() {
    saman::block_on_current(async {
        let w = world().await;
        put(&w.alpha.join("src/a.rs"), "a").await;
        put(&w.alpha.join("Makefile"), "a:\n").await;
        assert!(allow_files(&w, "Makefile").await.is_err());
        allow_files(&w, "").await.unwrap();
        let db = &w.writer.db;
        assert!(changes(db, &w.alpha, &["src/a.rs"], false).await);
        assert!(changes(db, &w.alpha, &["src/new.rs"], false).await);
        for name in [
            "Makefile",
            "build.rs",
            ".github/x.yml",
            ".claude/settings.json",
            ".git/config",
            "run.sh",
            "../out.rs",
        ] {
            assert!(!changes(db, &w.alpha, &[name], false).await, "{name}");
        }
        assert!(!changes(db, &w.alpha, &["src/a.rs", "Makefile"], false).await);
    });
}

#[test]
fn a_move_with_one_path_asks() {
    saman::block_on_current(async {
        let w = world().await;
        put(&w.alpha.join("src/a.rs"), "a").await;
        allow_files(&w, "src").await.unwrap();
        let db = &w.writer.db;
        assert!(changes(db, &w.alpha, &["src/a.rs", "src/b.rs"], true).await);
        assert!(!changes(db, &w.alpha, &["src/a.rs"], true).await);
        assert!(!changes(db, &w.alpha, &["src/a.rs", "b.rs"], true).await);
        assert!(!changes(db, &w.alpha, &[], false).await);
    });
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
