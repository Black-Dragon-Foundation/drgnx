//! What a read of a file says of the memories: a real work.db and files on disk; no index and no project.
//!
//! test-pattern: D (a temp work.db and a temp records' folder with hand-made git folders).

use std::path::{Path, PathBuf};

use norn::scope::Caller;
use norn::store::CoordDb;
use norn::write::memory::{Anchor, Authority, MemType, MemoryFields, Scope, Source, write};

use super::of_read;
use urdr::graph::{Class, TxMeta};

/// One memory of the test: its description, its scope and the anchored path.
type Note = (&'static str, Scope, &'static str);

fn project(name: &str) -> Scope {
    Scope::Project(name.to_owned())
}

/// The records' folder, a repository itself, with the repository `drgnx` below it and its linked worktree `w`; each of
/// FILES written below the folder.
fn records(b: &saman::Blocking, dir: &Path, files: &[&str]) -> PathBuf {
    let root = dir.join("org");
    let admin = root.join("drgnx/.git/worktrees/w");
    eitri::fs::create_dir_all(b, root.join(".git")).unwrap();
    eitri::fs::create_dir_all(b, &admin).unwrap();
    put(b, &admin.join("commondir"), "../..\n");
    put(
        b,
        &root.join("drgnx/.claude/worktrees/w/.git"),
        &format!("gitdir: {}\n", admin.display()),
    );
    for f in files {
        put(b, &root.join(f), "x\n");
    }
    root
}

fn put(b: &saman::Blocking, path: &Path, text: &str) {
    eitri::fs::create_dir_all(b, path.parent().unwrap()).unwrap();
    eitri::fs::write(b, path, text).unwrap();
}

async fn noted(db: &CoordDb, notes: &[Note]) {
    for (description, scope, path) in notes.iter().cloned() {
        let fields = MemoryFields {
            name: description.replace(' ', "-"),
            mem_type: MemType::Project,
            description: description.to_owned(),
            body: format!("The note named {description} is about {path}."),
            why: None,
            how: None,
            source: Source::default(),
            scope,
            authority: Authority::Fact,
            anchors: vec![Anchor::File {
                path: path.to_owned(),
                hash: None,
            }],
            do_not_recall: false,
            derived_from: Vec::new(),
            mirror: None,
        };
        let user = Caller::user();
        let meta = TxMeta::new("user", Class::User, "test");
        db.write(meta, move |tx| Ok(write(tx, fields, None, &user)?))
            .await
            .unwrap();
    }
}

/// The descriptions that the read of FILE names, sorted.
async fn named(db: &CoordDb, records: &Path, file: &Path) -> Vec<String> {
    let folder = records.to_path_buf();
    let lines = of_read(db, file.to_path_buf(), async move { Some(folder) })
        .await
        .unwrap();
    let mut out: Vec<String> = lines
        .iter()
        .map(|l| l.rsplit(": ").next().unwrap_or(l).to_owned())
        .collect();
    out.sort();
    out
}

/// Runs TEST with a work.db and a records' folder that holds FILES.
fn with<F, Fut>(files: &[&str], test: F)
where
    F: FnOnce(CoordDb, PathBuf, PathBuf) -> Fut,
    Fut: Future<Output = ()>,
{
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let db = norn::scope::testkit::coord_at(dir.path().join("work.db")).await;
        let (at, files) = (
            dir.path().to_path_buf(),
            files.iter().map(|f| (*f).to_owned()).collect::<Vec<_>>(),
        );
        let root = crate::clock::blocking(move |b| {
            let files: Vec<&str> = files.iter().map(String::as_str).collect();
            let other = at.join("other");
            eitri::fs::create_dir_all(b, other.join(".git")).unwrap();
            for f in &files {
                put(b, &other.join(f), "x\n");
            }
            records(b, &at, &files)
        })
        .await
        .unwrap();
        test(db, root, dir.path().join("other")).await;
    });
}

#[test]
fn a_file_outside_the_records_folder_gets_no_line() {
    with(&["README.md"], |db, root, other| async move {
        noted(&db, &[("overview readme", Scope::Org, "README.md")]).await;
        assert_eq!(
            named(&db, &root, &root.join("README.md")).await,
            ["overview readme"]
        );
        assert!(named(&db, &root, &other.join("README.md")).await.is_empty());
    });
}

#[test]
fn an_anchor_means_the_records_folders_own_file_before_a_repositorys() {
    with(
        &["src/lib.rs", "drgnx/src/lib.rs"],
        |db, root, _| async move {
            noted(&db, &[("outer library", Scope::Org, "src/lib.rs")]).await;
            assert_eq!(
                named(&db, &root, &root.join("src/lib.rs")).await,
                ["outer library"]
            );
            assert!(
                named(&db, &root, &root.join("drgnx/src/lib.rs"))
                    .await
                    .is_empty()
            );
        },
    );
}

#[test]
fn a_read_in_a_worktree_names_the_memories_of_the_repositorys_file() {
    with(&["drgnx/src/a.rs"], |db, root, _| async move {
        noted(
            &db,
            &[
                ("short anchor", Scope::Org, "src/a.rs"),
                ("prefixed path spelling", Scope::Org, "drgnx/src/a.rs"),
            ],
        )
        .await;
        let worktree = root.join("drgnx/.claude/worktrees/w/src/a.rs");
        assert_eq!(
            named(&db, &root, &worktree).await,
            ["prefixed path spelling", "short anchor"]
        );
    });
}

#[test]
fn a_memory_of_a_project_shows_for_the_files_of_that_project_only() {
    with(&["README.md", "drgnx/src/a.rs"], |db, root, _| async move {
        noted(
            &db,
            &[
                ("editor repository", project("drgnx"), "src/a.rs"),
                ("retired framework", project("nidhogg"), "src/a.rs"),
                ("foundation folder", project("org"), "README.md"),
                ("shared everywhere", Scope::Org, "README.md"),
            ],
        )
        .await;
        for file in ["drgnx/src/a.rs", "drgnx/.claude/worktrees/w/src/a.rs"] {
            assert_eq!(
                named(&db, &root, &root.join(file)).await,
                ["editor repository"]
            );
        }
        assert_eq!(
            named(&db, &root, &root.join("README.md")).await,
            ["foundation folder", "shared everywhere"]
        );
    });
}

#[test]
fn a_read_names_five_memories_and_counts_the_rest() {
    with(&["src/a.rs"], |db, root, _| async move {
        noted(
            &db,
            &[
                ("slot queue order", Scope::Org, "src/a.rs"),
                ("gate pass records", Scope::Org, "src/a.rs"),
                ("hook refuses paths", Scope::Org, "src/a.rs"),
                ("vectors on graphics", Scope::Org, "src/a.rs"),
                ("worktree index overlay", Scope::Org, "src/a.rs"),
                ("broken deny list", Scope::Org, "src/a.rs"),
            ],
        )
        .await;
        let folder = root.clone();
        let lines = of_read(&db, root.join("src/a.rs"), async move { Some(folder) })
            .await
            .unwrap();
        assert_eq!(lines.len(), 6, "{lines:?}");
        assert!(
            lines[..5].iter().all(|l| l.starts_with("memory memory:")),
            "{lines:?}"
        );
        assert!(
            lines[5].starts_with("+1 more: memory op=read id=memory:"),
            "{lines:?}"
        );
    });
}
