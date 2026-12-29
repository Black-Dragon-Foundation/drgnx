//! Records judged for an answer to an agent. The files are fixtures under a temp HOME; nothing here reads `~`.

use std::path::{Path, PathBuf};

use serde_json::json;
use urdr::graph::entity::{self, EntityNew, Home, Origin};
use urdr::graph::link;
use urdr::graph::{Class, TxMeta};

use super::*;
use crate::deny::DENY_FILE;
use crate::scope::Caller;
use crate::write::memory::{Anchor, Authority, MemType, MemoryFields, Scope, Source, write};

struct Fx {
    _dir: tempfile::TempDir,
    db: CoordDb,
    home: PathBuf,
    config: PathBuf,
}

impl Fx {
    /// The entity ID of KIND with DATA, in the project whose entity is PROJECT; its number.
    async fn add(&self, kind: &str, id: &str, data: Value, project: Option<i64>) -> i64 {
        let (kind, id) = (kind.to_owned(), id.to_owned());
        self.db
            // the hub writes comments, huddles and the other kinds that are its own
            .write(TxMeta::new("hub", Class::System, "t"), move |tx| {
                let home = match project {
                    Some(n) => Home::project(n),
                    None if kind == "project" => Home::ITSELF,
                    None => Home::found(None, "a fixture"),
                };
                Ok(entity::create(
                    tx,
                    EntityNew {
                        id,
                        kind,
                        home,
                        title: Some("a title".into()),
                        status: None,
                        body: None,
                        priority: None,
                        assignee: None,
                        data,
                        origin: Origin::Recorded,
                        source: None,
                    },
                )?
                .n)
            })
            .await
            .unwrap()
    }

    async fn put(&self, id: &str, data: Value) -> i64 {
        self.add("note", id, data, None).await
    }

    async fn link(&self, src: i64, kind: &'static str, dst: i64) {
        self.db
            .write(TxMeta::new("hub", Class::System, "t"), move |tx| {
                link::add(tx, src, kind, dst, None, Origin::Recorded, None)?;
                Ok(())
            })
            .await
            .unwrap();
    }

    /// Which of IDS the list keeps out.
    async fn kept(&self, b: &saman::Blocking, ids: &[&str]) -> Vec<String> {
        let kept = kept_by(&self.db, self.list(b));
        let ids: Vec<String> = ids.iter().map(|i| (*i).to_owned()).collect();
        kept.judge(ids.clone()).await.unwrap();
        ids.into_iter().filter(|i| kept.keeps(i)).collect()
    }

    fn list(&self, b: &saman::Blocking) -> Arc<DenyList> {
        Arc::new(DenyList::load(b, &self.home, &self.config))
    }

    fn entries(&self, b: &saman::Blocking, text: &str) {
        eitri::replace_file(b, &self.config.join(DENY_FILE), text.as_bytes()).unwrap();
    }

    fn deny(&self, b: &saman::Blocking, file: &Path) {
        let text = json!({"version": 1, "entries": [{"kind": "file", "path": file}]});
        self.entries(b, &text.to_string());
    }
}

/// A store with a record tied to `secret.md`, one tied to `open.md` and one with no tie.
async fn fx() -> (Fx, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let config = dir.path().join("config");
    let work = dir.path().join("work");
    for d in [&home, &config, &work] {
        eitri::fs::create_dir_all_async(d).await.unwrap();
    }
    let work = eitri::fs::canonicalize_async(&work).await.unwrap();
    let db = crate::store::tests::coord_at(dir.path().join("work.db")).await;
    let fx = Fx {
        _dir: dir,
        db,
        home,
        config,
    };
    let secret = work.join("secret.md");
    fx.put("note:n-secret", json!({"path": secret})).await;
    fx.put("note:n-open", json!({"path": work.join("open.md")}))
        .await;
    fx.put("note:n-free", json!({})).await;
    (fx, secret)
}

const THREE: [&str; 3] = ["note:n-secret", "note:n-open", "note:n-free"];

#[test]
fn a_record_tied_to_a_denied_file_is_kept_out_and_counted() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, secret) = fx().await;
            fx.deny(b, &secret);
            let kept = kept_by(&fx.db, fx.list(b));
            kept.judge(THREE.map(str::to_owned).to_vec()).await.unwrap();
            assert!(kept.keeps("note:n-secret"));
            assert!(kept.keeps("note:n-secret"));
            assert!(!kept.keeps("note:n-open"));
            assert!(!kept.keeps("note:n-free"));
            assert_eq!(kept.left_out(), 1);
            assert_eq!(
                kept.noted("a".into()),
                "a\n1 record is kept out by your deny list"
            );
        })
    })
    .unwrap();
}

#[test]
fn a_record_that_was_not_judged_is_kept_out() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, _) = fx().await;
            let kept = kept_by(&fx.db, fx.list(b));
            assert!(kept.keeps("note:n-open"));
            assert_eq!(kept.left_out(), 0, "nothing is counted that was not judged");
        })
    })
    .unwrap();
}

#[test]
fn a_read_judges_what_it_asks_about_and_counts_only_its_answer() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, secret) = fx().await;
            fx.deny(b, &secret);
            let kept = kept_by(&fx.db, fx.list(b));
            let shown = kept
                .read(&fx.db, |_, kept| {
                    Ok(THREE
                        .into_iter()
                        .filter(|id| !kept.keeps(id))
                        .collect::<Vec<_>>())
                })
                .await
                .unwrap();
            assert_eq!(shown, ["note:n-open", "note:n-free"]);
            assert_eq!(kept.left_out(), 1);
        })
    })
    .unwrap();
}

#[test]
fn a_broken_list_keeps_out_every_record_with_a_tie() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, _) = fx().await;
            fx.entries(b, "{ not json");
            // the list as a door has it: a list that is only read is not closed
            let deny = crate::deny::SharedDeny::load(b, &fx.home, &fx.config);
            let kept = kept_out(&fx.db, &deny).await.unwrap();
            kept.judge(THREE.map(str::to_owned).to_vec()).await.unwrap();
            let out: Vec<&str> = THREE.into_iter().filter(|id| kept.keeps(id)).collect();
            assert_eq!(out, ["note:n-secret", "note:n-open"]);
        })
    })
    .unwrap();
}

/// Pattern D. Three answers: a record may go, the list keeps it, and nobody can say now, in the words of what failed: the
/// look at the list, or the store. A record with no tie needs no list.
#[test]
fn a_question_that_cannot_be_asked_is_no_word_of_the_list() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, secret) = fx().await;
            fx.deny(b, &secret);
            let deny = crate::deny::SharedDeny::load(b, &fx.home, &fx.config);
            let fails = Arc::new(std::sync::atomic::AtomicBool::new(true));
            let on = fails.clone();
            deny.at_each_step(move |_, _| {
                let fails = on.load(std::sync::atomic::Ordering::SeqCst);
                assert!(!fails, "the look dies");
            });
            let ask = async |ids: &[&str]| {
                let ids = ids.iter().map(|id| (*id).to_owned()).collect();
                records_now(&fx.db, &deny, ids).await
            };
            let said = ask(&["note:n-open"]).await;
            assert_eq!(said.kept, ["note:n-open".to_owned()].into());
            let why = said.not_now.expect("the look died");
            assert!(why.starts_with("the deny list cannot be asked: "), "{why}");
            assert_eq!(ask(&["note:n-free"]).await, Said::default());
            let file = secret.to_string_lossy().into_owned();
            let said = paths_now(&deny, None, vec![file.clone()]).await;
            assert!(said.not_now.is_some(), "{said:?}");

            fails.store(false, std::sync::atomic::Ordering::SeqCst);
            let kept = |id: &str| Said {
                kept: [id.to_owned()].into(),
                not_now: None,
            };
            assert_eq!(ask(&THREE).await, kept("note:n-secret"));
            assert_eq!(
                paths_now(&deny, None, vec![file.clone()]).await,
                kept(&file)
            );

            fx.db.end(b);
            let said = ask(&["note:n-free"]).await;
            assert_eq!(said.kept, ["note:n-free".to_owned()].into());
            let why = said.not_now.expect("the store is closed");
            assert!(
                why.starts_with("the store of the records cannot be read: "),
                "{why}"
            );
        })
    })
    .unwrap();
}
/// A project whose main checkout holds the denied `secret.md`: its number.
async fn project(fx: &Fx, secret: &Path) -> i64 {
    let root = secret.parent().unwrap();
    fx.add("project", "project:p", json!({"path": root}), None)
        .await
}

#[test]
fn a_comment_and_a_reply_take_the_judgement_of_their_record() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, secret) = fx().await;
            fx.deny(b, &secret);
            let spec = fx
                .add("spec", "spec:s", json!({"path": secret}), None)
                .await;
            let on = fx.add("comment", "comment:1", json!({}), None).await;
            fx.link(on, "comments_on", spec).await;
            let reply = fx.add("comment", "comment:2", json!({}), None).await;
            fx.link(reply, "replies_to", on).await;
            fx.add("comment", "comment:3", json!({}), None).await;
            assert_eq!(
                fx.kept(b, &["comment:1", "comment:2", "comment:3"]).await,
                ["comment:1", "comment:2"]
            );
        })
    })
    .unwrap();
}

#[test]
fn a_findings_source_lies_under_its_projects_root() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, secret) = fx().await;
            fx.deny(b, &secret);
            let p = project(&fx, &secret).await;
            let data = |path: &str| json!({"sources": [{"path": path, "lines": "1-2"}]});
            fx.add("finding", "finding:in", data("secret.md"), Some(p))
                .await;
            fx.add("finding", "finding:other", data("open.md"), Some(p))
                .await;
            assert_eq!(
                fx.kept(b, &["finding:in", "finding:other"]).await,
                ["finding:in"]
            );
        })
    })
    .unwrap();
}

#[test]
fn a_note_takes_the_judgement_of_the_file_and_the_task_it_is_about() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, secret) = fx().await;
            fx.deny(b, &secret);
            let p = project(&fx, &secret).await;
            let file = fx.add("file", "file:secret.md", json!({}), Some(p)).await;
            let task = fx
                .add("task", "task:t", json!({"path": secret}), Some(p))
                .await;
            for (id, target) in [("note:of-file", file), ("note:of-task", task)] {
                let note = fx.add("note", id, json!({}), Some(p)).await;
                fx.link(note, "about", target).await;
            }
            assert_eq!(
                fx.kept(b, &["note:of-file", "note:of-task", "file:secret.md"])
                    .await,
                ["note:of-file", "note:of-task", "file:secret.md"]
            );
        })
    })
    .unwrap();
}

#[test]
fn a_packages_test_edits_tie_it() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, secret) = fx().await;
            fx.deny(b, &secret);
            let p = project(&fx, &secret).await;
            let data = json!({"test_edits": [{"path": "secret.md"}]});
            fx.add("review_package", "review_package:p", data, Some(p))
                .await;
            assert_eq!(
                fx.kept(b, &["review_package:p"]).await,
                ["review_package:p"]
            );
        })
    })
    .unwrap();
}

#[test]
fn a_lanes_owned_paths_tie_it() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, secret) = fx().await;
            let folder = secret.parent().unwrap().join("closed");
            eitri::fs::create_dir_all(b, &folder).unwrap();
            let text = json!({"version": 1, "entries": [{"kind": "folder", "path": folder}]});
            fx.entries(b, &text.to_string());
            let p = project(&fx, &secret).await;
            fx.add("lane", "lane:in", json!({"owns": ["closed/**"]}), Some(p))
                .await;
            fx.add("lane", "lane:out", json!({"owns": ["src/**"]}), Some(p))
                .await;
            assert_eq!(fx.kept(b, &["lane:in", "lane:out"]).await, ["lane:in"]);
        })
    })
    .unwrap();
}

#[test]
fn a_relative_path_with_no_project_root_is_kept_out() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, secret) = fx().await;
            fx.deny(b, &secret);
            fx.put("note:rel", json!({"sources": [{"path": "open.md"}]}))
                .await;
            assert_eq!(fx.kept(b, &["note:rel"]).await, ["note:rel"]);
        })
    })
    .unwrap();
}

/// LINK from a record of KIND, with no tie of its own, to a task in the denied file and to one in another: only the
/// first is kept out.
fn takes_its_tasks_judgement(kind: &'static str, link: &'static str) {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, secret) = fx().await;
            fx.deny(b, &secret);
            let open = secret.with_file_name("open.md");
            let mut ids = Vec::new();
            for (name, file) in [("in", secret.clone()), ("out", open)] {
                let task = fx
                    .add("task", &format!("task:{name}"), json!({"path": file}), None)
                    .await;
                let id = format!("{kind}:{name}");
                let record = fx.add(kind, &id, json!({}), None).await;
                fx.link(record, link, task).await;
                ids.push(id);
            }
            let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
            assert_eq!(fx.kept(b, &ids).await, [ids[0]]);
        })
    })
    .unwrap();
}

#[test]
fn a_review_package_takes_the_judgement_of_its_task() {
    takes_its_tasks_judgement("review_package", "package_of");
}

#[test]
fn an_implementers_report_takes_the_judgement_of_its_task() {
    takes_its_tasks_judgement("impl_report", "impl_report_of");
}

#[test]
fn a_recap_takes_the_judgement_of_its_task() {
    takes_its_tasks_judgement("recap", "recap_of");
}

#[test]
fn a_dead_end_takes_the_judgement_of_its_task() {
    takes_its_tasks_judgement("dead_end", "dead_end_of");
}

#[test]
fn a_report_takes_the_judgement_of_its_task() {
    takes_its_tasks_judgement("report", "report_of");
}

#[test]
fn a_huddle_takes_the_files_of_its_clash_card() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, secret) = fx().await;
            fx.deny(b, &secret);
            let p = project(&fx, &secret).await;
            fx.add("task", "task:J#1", json!({}), Some(p)).await;
            fx.db
                .write(TxMeta::new("user", Class::User, "t"), |tx| {
                    for (key, file) in [("k-in", "secret.md"), ("k-out", "open.md")] {
                        tx.sql().execute(
                            "insert into card (task, kind, data) values ('J#1', 'clash', ?1)",
                            [json!({"key": key, "files": [file]}).to_string()],
                        )?;
                    }
                    Ok(())
                })
                .await
                .unwrap();
            fx.add("huddle", "huddle:in", json!({"clash": "k-in"}), None)
                .await;
            fx.add("huddle", "huddle:out", json!({"clash": "k-out"}), None)
                .await;
            assert_eq!(
                fx.kept(b, &["huddle:in", "huddle:out"]).await,
                ["huddle:in"]
            );
        })
    })
    .unwrap();
}

/// The cost of the judgement of one answer of the usual size (50 records) over a store with 5,000 tied records. No limit
/// yet: the figure of a quiet desktop sets it.
#[test]
#[ignore = "timing: judge_one_answer_over_5000_tied_records"]
fn judge_one_answer_over_5000_tied_records() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, secret) = fx().await;
            fx.deny(b, &secret);
            let work = secret.parent().unwrap().to_path_buf();
            let files: Vec<PathBuf> = (0..500).map(|i| work.join(format!("f{i}.md"))).collect();
            for f in &files {
                eitri::replace_file(b, f, b"x").unwrap();
            }
            fx.db
                .write(TxMeta::new("user", Class::User, "t"), move |tx| {
                    for i in 0..5000 {
                        entity::create(
                            tx,
                            EntityNew {
                                id: format!("note:n-{i}"),
                                kind: "note".into(),
                                home: Home::found(None, "a fixture"),
                                title: None,
                                status: None,
                                body: None,
                                priority: None,
                                assignee: None,
                                data: json!({"path": files[i % files.len()]}),
                                origin: Origin::Recorded,
                                source: None,
                            },
                        )?;
                    }
                    Ok(())
                })
                .await
                .unwrap();
            let list = fx.list(b);
            let answer: Vec<String> = (0..50).map(|i| format!("note:n-{}", i * 97)).collect();
            let mut times = Vec::new();
            for _ in 0..100 {
                let t = stund::real::instant();
                let kept = kept_by(&fx.db, list.clone());
                kept.judge(answer.clone()).await.unwrap();
                std::hint::black_box(kept.left_out());
                times.push(t.elapsed().as_micros());
            }
            times.sort_unstable();
            let p95 = times[times.len() * 95 / 100];
            annall::err_line(&format!("judge 50 records over 5000 tied: p95 {p95} us"));
        })
    })
    .unwrap();
}

/// A read that has a full page stops at once when it asked about nothing. When it asked, it goes on until it asked
/// about as many records as are judged, so a long row of kept-out ones costs few passes.
#[test]
fn a_read_that_asked_takes_a_larger_step() {
    let kept = KeptOut::of(&["task:a", "task:b"]);
    assert!(kept.may_stop());
    kept.keeps("task:a");
    assert!(kept.may_stop(), "a judged record is not asked about");
    let exploring = KeptOut {
        judge: None,
        ..KeptOut::of(&["task:a", "task:b"])
    };
    saman::lock(&exploring.asked).insert("task:c".into());
    assert!(!exploring.may_stop());
    saman::lock(&exploring.asked).insert("task:d".into());
    assert!(exploring.may_stop());
}

#[test]
fn a_run_takes_the_ties_of_what_it_ran_for() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, secret) = fx().await;
            let task = fx
                .add("task", "task:J#9", json!({"path": &secret}), None)
                .await;
            let run = fx.add("run", "run:r", json!({}), None).await;
            fx.link(run, "ran_for", task).await;
            fx.add("ruling", "ruling:r", json!({"task": "J#9"}), None)
                .await;
            assert!(fx.kept(b, &["run:r", "ruling:r"]).await.is_empty());
            fx.deny(b, &secret);
            assert_eq!(
                fx.kept(b, &["run:r", "ruling:r"]).await,
                ["run:r", "ruling:r"]
            );
        })
    })
    .unwrap();
}

/// The list names a file of the main checkout; a record names the same file by its path in a linked worktree. While the
/// worktree is there its own `.git` tells the main checkout; when it is gone, the folder of drgnx's worktrees tells it,
/// and a path that nothing tells stays in.
#[test]
fn a_record_tied_to_a_worktrees_path_is_judged_as_the_main_checkouts_file() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, _) = fx().await;
            let base = eitri::fs::canonicalize(b, fx.config.parent().unwrap()).unwrap();
            let main = base.join("main");
            let beside = base.join("wt");
            let own = main.join(".claude/worktrees/x");
            for (tree, name) in [(&beside, "wt"), (&own, "x")] {
                let gitdir = main.join(".git/worktrees").join(name);
                eitri::fs::create_dir_all(b, &gitdir).unwrap();
                eitri::fs::create_dir_all(b, tree.join("sub")).unwrap();
                eitri::replace_file(b, &gitdir.join("commondir"), b"../..\n").unwrap();
                let pointer = format!("gitdir: {}\n", gitdir.display());
                eitri::replace_file(b, &tree.join(".git"), pointer.as_bytes()).unwrap();
            }
            eitri::fs::create_dir_all(b, main.join("sub")).unwrap();
            let project = fx
                .add("project", "project:p", json!({"path": main}), None)
                .await;
            let mut ids = Vec::new();
            for (tree, name) in [(&beside, "wt"), (&own, "x")] {
                let (held, open) = (tree.join("sub/in.md"), tree.join("sub/open.md"));
                for (id, kind, data) in [
                    (format!("memory:{name}"), "memory", json!({"path": held})),
                    (
                        format!("finding:{name}"),
                        "finding",
                        json!({"sources": [{"path": held}]}),
                    ),
                    (
                        format!("decision:{name}"),
                        "decision",
                        json!({"path": held}),
                    ),
                    (format!("note:{name}-open"), "note", json!({"path": open})),
                ] {
                    fx.add(kind, &id, data, Some(project)).await;
                    ids.push(id);
                }
            }
            // a folder of the main checkout that is gone is the checkout's own
            fx.add(
                "note",
                "note:gone-in-main",
                json!({"path": main.join("gone/open.md")}),
                Some(project),
            )
            .await;
            ids.push("note:gone-in-main".into());
            let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
            let of_the_file = [
                "memory:wt",
                "finding:wt",
                "decision:wt",
                "memory:x",
                "finding:x",
                "decision:x",
            ];

            fx.deny(b, &main.join("sub/in.md"));
            assert_eq!(fx.kept(b, &ids).await, of_the_file, "with the worktrees");

            eitri::fs::remove_dir_all(b, &beside).unwrap();
            eitri::fs::remove_dir_all(b, &own).unwrap();
            let gone = fx.kept(b, &ids).await;
            let mut expected = of_the_file.to_vec();
            // beside the checkout nothing tells which file `open.md` was: it stays in
            expected.insert(3, "note:wt-open");
            assert_eq!(gone, expected, "without the worktrees");

            fx.entries(b, &json!({"version": 1, "entries": []}).to_string());
            assert_eq!(fx.kept(b, &ids).await, Vec::<String>::new());
        })
    })
    .unwrap();
}

// ---- records of the hub itself (an org-wide memory, a note, a finding): their relative paths lie below the records' folder

/// The records' folder of the test: a mirror below its `docs/` says where it is, and the repository `drgnx` lies below
/// it. FILES are written below it.
async fn records_folder(fx: &Fx, b: &saman::Blocking, files: &[&str]) -> PathBuf {
    let org = fx.home.parent().unwrap().join("org");
    eitri::fs::create_dir_all(b, org.join("drgnx/.git")).unwrap();
    let org = eitri::fs::canonicalize(b, org).unwrap();
    for f in files {
        file(b, &org.join(f));
    }
    mirror_at(fx, &org).await;
    org
}

/// A live mirror below the `docs/` of FOLDER, which says that the records are there.
async fn mirror_at(fx: &Fx, folder: &Path) {
    let (path, root) = (
        folder
            .join("docs/plans/p.md")
            .to_string_lossy()
            .into_owned(),
        folder.to_string_lossy().into_owned(),
    );
    fx.db
        .write(TxMeta::new("hub", Class::System, "t"), move |tx| {
            tx.sql().execute(
                "insert into mirror (path, head, kind, root, state, data) \
                 values (?1, 'plan:p', 'plans', ?2, 'clean', '{}')",
                (path, root),
            )?;
            Ok(())
        })
        .await
        .unwrap();
}

fn file(b: &saman::Blocking, path: &Path) {
    eitri::fs::create_dir_all(b, path.parent().unwrap()).unwrap();
    eitri::fs::write(b, path, "x\n").unwrap();
}

/// A memory NAME of SCOPE, written as the tools write it, that anchors ANCHORS; its id.
async fn memory(fx: &Fx, name: &str, scope: Scope, anchors: &[&str]) -> String {
    let fields = MemoryFields {
        name: name.to_owned(),
        mem_type: MemType::Project,
        description: "a fact of the test".to_owned(),
        body: "The fact of this note is small.".to_owned(),
        why: None,
        how: None,
        source: Source::default(),
        scope,
        authority: Authority::Fact,
        anchors: anchors.iter().map(|a| Anchor::parse(a).unwrap()).collect(),
        do_not_recall: false,
        derived_from: Vec::new(),
    };
    let user = Caller::user();
    fx.db
        .write(TxMeta::new("user", Class::User, "t"), move |tx| {
            Ok(write(tx, fields, None, &user)?.id)
        })
        .await
        .unwrap()
}

/// A note of the hub itself (not of one project) with DATA.
async fn hub_note(fx: &Fx, id: &str, data: Value) {
    let id = id.to_owned();
    fx.db
        .write(TxMeta::new("hub", Class::System, "t"), move |tx| {
            entity::create(
                tx,
                EntityNew {
                    id,
                    kind: "note".into(),
                    home: Home::HUB,
                    title: Some("a title".into()),
                    status: None,
                    body: None,
                    priority: None,
                    assignee: None,
                    data,
                    origin: Origin::Recorded,
                    source: None,
                },
            )?;
            Ok(())
        })
        .await
        .unwrap();
}

/// Which of IDS the list in force keeps out, and what the answer says of them.
async fn judged(fx: &Fx, b: &saman::Blocking, ids: &[String]) -> (Vec<String>, Option<String>) {
    let kept = kept_by(&fx.db, fx.list(b));
    kept.judge(ids.to_vec()).await.unwrap();
    let out = ids.iter().filter(|id| kept.keeps(id)).cloned().collect();
    (out, kept.note())
}

fn denies(fx: &Fx, b: &saman::Blocking, files: &[PathBuf]) {
    let entries: Vec<Value> = files
        .iter()
        .map(|f| json!({"kind": "file", "path": f}))
        .collect();
    fx.entries(b, &json!({"version": 1, "entries": entries}).to_string());
}

#[test]
fn an_org_record_that_names_an_ordinary_file_is_shown() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, _) = fx().await;
            let org = records_folder(&fx, b, &["drgnx/AGENTS.md", "docs/specs/x.md"]).await;
            file(b, &fx.home.join("conf/a.toml"));
            denies(&fx, b, &[org.join("secret.md")]);
            hub_note(
                &fx,
                "note:cites",
                json!({"sources": [{"path": "docs/specs/x.md"}]}),
            )
            .await;
            let ids = [
                memory(&fx, "below", Scope::Org, &["file:drgnx/AGENTS.md"]).await,
                memory(&fx, "own", Scope::Org, &["file:docs/specs/x.md"]).await,
                memory(&fx, "symbol", Scope::Org, &["symbol:drgnx/AGENTS.md#Tests"]).await,
                memory(&fx, "home", Scope::Org, &["file:~/conf/a.toml"]).await,
                "note:cites".to_owned(),
            ];
            assert_eq!(judged(&fx, b, &ids).await, (Vec::new(), None));
        })
    })
    .unwrap();
}

#[test]
fn an_org_record_of_a_denied_file_stays_out_wherever_the_file_lies() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, _) = fx().await;
            let org = records_folder(&fx, b, &["secret.md", "drgnx/src/secret.rs"]).await;
            file(b, &fx.home.join("conf/a.toml"));
            denies(
                &fx,
                b,
                &[
                    org.join("secret.md"),
                    org.join("drgnx/src/secret.rs"),
                    fx.home.join("conf/a.toml"),
                ],
            );
            let ids = [
                memory(&fx, "own", Scope::Org, &["file:secret.md"]).await,
                memory(&fx, "below", Scope::Org, &["file:src/secret.rs"]).await,
                memory(&fx, "symbol", Scope::Org, &["symbol:drgnx/src/secret.rs#f"]).await,
                memory(&fx, "home", Scope::Org, &["file:~/conf/a.toml"]).await,
                memory(&fx, "open", Scope::Org, &["file:src/open.rs"]).await,
            ];
            assert_eq!(
                judged(&fx, b, &ids).await,
                (
                    ids[..4].to_vec(),
                    Some("4 records are kept out by your deny list".to_owned())
                )
            );
        })
    })
    .unwrap();
}

#[test]
fn with_no_records_folder_the_answer_says_that_the_files_have_no_place() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, secret) = fx().await;
            fx.deny(b, &secret);
            let ids = [
                "note:n-secret".to_owned(),
                memory(&fx, "lost", Scope::Org, &["file:drgnx/AGENTS.md"]).await,
            ];
            assert_eq!(
                judged(&fx, b, &ids).await,
                (
                    ids.to_vec(),
                    Some(
                        "1 record is kept out by your deny list; 1 record is kept out because it names a file \
                         that has no known place"
                            .to_owned()
                    )
                )
            );
        })
    })
    .unwrap();
}

#[test]
fn a_path_that_leaves_the_records_folder_has_no_place() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, secret) = fx().await;
            fx.deny(b, &secret);
            records_folder(&fx, b, &["drgnx/AGENTS.md"]).await;
            let ids = [
                memory(&fx, "up", Scope::Org, &["file:../up.md"]).await,
                memory(&fx, "variable", Scope::Org, &["file:$RUN/hub.sock"]).await,
                memory(&fx, "plain", Scope::Org, &["file:drgnx/AGENTS.md"]).await,
            ];
            assert_eq!(
                judged(&fx, b, &ids).await,
                (
                    ids[..2].to_vec(),
                    Some(
                        "2 records are kept out because they name files that have no known place"
                            .to_owned()
                    )
                )
            );
        })
    })
    .unwrap();
}

#[test]
fn the_memory_that_names_a_file_places_it_and_not_who_named_it_first() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, _) = fx().await;
            let org = records_folder(&fx, b, &["secret.md", "lib.md"]).await;
            let own = fx.home.parent().unwrap().join("own");
            file(b, &own.join("secret.md"));
            file(b, &own.join("lib.md"));
            fx.add("project", "project:p", json!({"path": own}), None)
                .await;
            denies(&fx, b, &[org.join("secret.md")]);
            let project = || Scope::Project("p".to_owned());
            // the entity `file:lib.md` is made by an org memory, `file:secret.md` by a memory of the project
            let ids = [
                memory(&fx, "org-lib", Scope::Org, &["file:lib.md"]).await,
                memory(&fx, "p-lib", project(), &["file:lib.md"]).await,
                memory(&fx, "p-secret", project(), &["file:secret.md"]).await,
                memory(&fx, "org-secret", Scope::Org, &["file:secret.md"]).await,
            ];
            assert_eq!(judged(&fx, b, &ids).await.0, ids[3..].to_vec());
        })
    })
    .unwrap();
}

#[test]
fn an_unreadable_list_keeps_out_every_org_record_with_a_tie() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, _) = fx().await;
            records_folder(&fx, b, &["drgnx/AGENTS.md"]).await;
            fx.entries(b, "{ not json");
            let ids = vec![
                memory(&fx, "tied", Scope::Org, &["file:drgnx/AGENTS.md"]).await,
                memory(&fx, "free", Scope::Org, &[]).await,
            ];
            let deny = crate::deny::SharedDeny::load(b, &fx.home, &fx.config);
            let kept = kept_out(&fx.db, &deny).await.unwrap();
            kept.judge(ids.clone()).await.unwrap();
            let out: Vec<&String> = ids.iter().filter(|id| kept.keeps(id)).collect();
            assert_eq!(out, [&ids[0]]);
            assert_eq!(
                kept.note().as_deref(),
                Some("1 record is kept out by your deny list")
            );
        })
    })
    .unwrap();
}

#[test]
fn a_suffix_does_not_hide_a_denied_file() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, _) = fx().await;
            let org = records_folder(&fx, b, &["docs/private/x.md"]).await;
            let own = fx.home.parent().unwrap().join("own");
            file(b, &own.join("secret.md"));
            fx.add("project", "project:p", json!({"path": own}), None)
                .await;
            denies(
                &fx,
                b,
                &[org.join("docs/private/x.md"), own.join("secret.md")],
            );
            let absolute = format!("{}@abc1234", org.join("docs/private/x.md").display());
            for (id, data) in [
                (
                    "note:section",
                    json!({"sources": [{"path": "docs/private/x.md#Findings"}]}),
                ),
                (
                    "note:locator",
                    json!({"locator": "docs/private/x.md@abc1234"}),
                ),
                ("note:absolute", json!({"path": absolute})),
            ] {
                hub_note(&fx, id, data).await;
            }
            let project = Scope::Project("p".to_owned());
            let ids = [
                "note:section".to_owned(),
                "note:locator".to_owned(),
                "note:absolute".to_owned(),
                memory(&fx, "line", Scope::Org, &["file:docs/private/x.md:12"]).await,
                memory(
                    &fx,
                    "commit",
                    Scope::Org,
                    &["file:docs/private/x.md@abc1234"],
                )
                .await,
                memory(&fx, "of-project", project, &["file:secret.md:12"]).await,
            ];
            assert_eq!(judged(&fx, b, &ids).await.0, ids.to_vec());
        })
    })
    .unwrap();
}

#[test]
fn a_wildcard_does_not_hide_a_denied_file() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, _) = fx().await;
            let org = records_folder(&fx, b, &["docs/private/x.md"]).await;
            let own = fx.home.parent().unwrap().join("own");
            file(b, &own.join("src/secret.rs"));
            let p = fx
                .add("project", "project:p", json!({"path": own}), None)
                .await;
            denies(
                &fx,
                b,
                &[org.join("docs/private/x.md"), own.join("src/secret.rs")],
            );
            for (id, data) in [
                ("note:deep", json!({"owns": ["docs/**/*.md"]})),
                ("note:all", json!({"owned": ["**/*.md"]})),
                (
                    "note:source",
                    json!({"sources": [{"path": "docs/private/*.md"}]}),
                ),
                ("note:paths", json!({"paths": "docs/priv?te/x.md"})),
            ] {
                hub_note(&fx, id, data).await;
            }
            fx.add(
                "note",
                "note:of-project",
                json!({"owned": ["src/*.rs"]}),
                Some(p),
            )
            .await;
            let ids = [
                "note:deep",
                "note:all",
                "note:source",
                "note:paths",
                "note:of-project",
            ]
            .map(str::to_owned);
            assert_eq!(judged(&fx, b, &ids).await.0, ids.to_vec());
        })
    })
    .unwrap();
}

#[test]
fn a_file_of_a_nested_repository_or_of_a_worktree_stays_out() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, _) = fx().await;
            let org = records_folder(&fx, b, &[]).await;
            let nested = org.join("drgnx/vendor/lib/docs/a.md");
            let linked = org.join("drgnx/.claude/worktrees/w/docs/b.md");
            let folder = org.join("drgnx/vendor/lib/private");
            for f in [&nested, &linked, &folder.join("c.md")] {
                file(b, f);
            }
            let entries = json!([
                {"kind": "file", "path": nested},
                {"kind": "file", "path": linked},
                {"kind": "folder", "path": folder},
            ]);
            fx.entries(b, &json!({"version": 1, "entries": entries}).to_string());
            hub_note(&fx, "note:pattern", json!({"owns": ["private/*.md"]})).await;
            let ids = [
                memory(&fx, "nested", Scope::Org, &["file:docs/a.md"]).await,
                memory(&fx, "linked", Scope::Org, &["file:docs/b.md"]).await,
                memory(&fx, "folder", Scope::Org, &["file:private/c.md"]).await,
                "note:pattern".to_owned(),
            ];
            assert_eq!(judged(&fx, b, &ids).await.0, ids.to_vec());
        })
    })
    .unwrap();
}

#[test]
fn mirrors_in_another_folder_do_not_say_where_the_records_are() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, _) = fx().await;
            let base = eitri::fs::canonicalize(b, fx.home.parent().unwrap()).unwrap();
            let denied = base.join("org/secret/x.md");
            file(b, &denied);
            // no repository lies below it, and it is none itself
            file(b, &base.join("stray/docs/plans/p.md"));
            mirror_at(&fx, &base.join("stray")).await;
            denies(&fx, b, &[denied]);
            let ids = [
                memory(&fx, "denied", Scope::Org, &["file:secret/x.md"]).await,
                memory(&fx, "unplaced", Scope::Org, &["file:docs/open.md"]).await,
            ];
            assert_eq!(
                judged(&fx, b, &ids).await,
                (
                    ids.to_vec(),
                    Some(
                        "2 records are kept out because they name files that have no known place"
                            .to_owned()
                    )
                )
            );
        })
    })
    .unwrap();
}

#[test]
fn an_entry_outside_the_records_folder_names_nothing_in_it() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, _) = fx().await;
            let org = records_folder(&fx, b, &["docs/x.md"]).await;
            let elsewhere = fx.home.parent().unwrap().join("elsewhere/docs");
            let settings = fx.home.join(".claude");
            let nested = org.join("drgnx/vendor/lib/docs/y.md");
            for f in [&elsewhere.join("a.md"), &settings.join("a.md"), &nested] {
                file(b, f);
            }
            let entries = json!([
                {"kind": "folder", "path": elsewhere},
                {"kind": "folder", "path": settings},
                {"kind": "file", "path": nested},
            ]);
            fx.entries(b, &json!({"version": 1, "entries": entries}).to_string());
            hub_note(&fx, "note:pattern", json!({"owns": ["docs/*.md"]})).await;
            let ids = [
                memory(&fx, "nested", Scope::Org, &["file:docs/y.md"]).await,
                memory(&fx, "doc", Scope::Org, &["file:docs/x.md"]).await,
                memory(&fx, "agent", Scope::Org, &["file:.claude/settings.json"]).await,
            ];
            assert_eq!(
                judged(&fx, b, &ids).await,
                (
                    ids[..1].to_vec(),
                    Some("1 record is kept out by your deny list".to_owned())
                )
            );
            // the pattern means `docs/y.md` of the nested repository too, so it goes with a list that names that one
            fx.entries(
                b,
                &json!({"version": 1, "entries": [{"kind": "folder", "path": elsewhere}]})
                    .to_string(),
            );
            let pattern = ["note:pattern".to_owned()];
            assert_eq!(judged(&fx, b, &pattern).await, (Vec::new(), None));
        })
    })
    .unwrap();
}

#[test]
fn a_file_of_a_linked_worktree_outside_the_records_folder_stays_out() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, _) = fx().await;
            let org = records_folder(&fx, b, &[]).await;
            let away = eitri::fs::canonicalize(b, fx.home.parent().unwrap())
                .unwrap()
                .join("away");
            let denied = away.join("docs/w.md");
            file(b, &denied);
            // as git lists a linked worktree: the path of its `.git` file
            let listed = org.join("drgnx/.git/worktrees/away/gitdir");
            eitri::fs::create_dir_all(b, listed.parent().unwrap()).unwrap();
            eitri::fs::write(b, &listed, format!("{}\n", away.join(".git").display())).unwrap();
            denies(&fx, b, &[denied]);
            let ids = [memory(&fx, "away", Scope::Org, &["file:docs/w.md"]).await];
            assert_eq!(judged(&fx, b, &ids).await.0, ids.to_vec());
        })
    })
    .unwrap();
}

#[test]
fn only_a_linked_worktree_outside_the_records_folder_is_a_candidate() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, _) = fx().await;
            let org = records_folder(&fx, b, &[]).await;
            let inside = org.join("drgnx/.claude/worktrees/in");
            let away = eitri::fs::canonicalize(b, fx.home.parent().unwrap())
                .unwrap()
                .join("away");
            for (name, at) in [("in", &inside), ("away", &away)] {
                eitri::fs::create_dir_all(b, at).unwrap();
                let entry = org.join("drgnx/.git/worktrees").join(name);
                eitri::fs::create_dir_all(b, &entry).unwrap();
                let gitdir = format!("{}\n", at.join(".git").display());
                eitri::fs::write(b, entry.join("gitdir"), gitdir).unwrap();
            }
            let checkouts = super::listed(b, &org).1;
            assert_eq!(checkouts, Some(vec![org.join("drgnx"), away]));

            // a denied file in the worktree below the folder, and in its main checkout, is known without it
            let (only, main) = (inside.join("docs/only.md"), org.join("drgnx/docs/main.md"));
            file(b, &only);
            file(b, &main);
            denies(&fx, b, &[only, main]);
            let ids = [
                memory(&fx, "only", Scope::Org, &["file:docs/only.md"]).await,
                memory(&fx, "main", Scope::Org, &["file:docs/main.md"]).await,
                memory(
                    &fx,
                    "by-worktree",
                    Scope::Org,
                    &["file:drgnx/.claude/worktrees/in/docs/main.md"],
                )
                .await,
            ];
            assert_eq!(judged(&fx, b, &ids).await.0, ids.to_vec());
        })
    })
    .unwrap();
}

#[test]
fn an_unreadable_list_is_the_reason_given_for_a_home_path() {
    saman::entry(|_| {
        saman::block_on_current(async {
            let (fx, _) = fx().await;
            let id = memory(&fx, "home", Scope::Org, &["file:~/conf/a.toml"]).await;
            // no list was told: nobody knows where HOME is
            let deny = crate::deny::SharedDeny::not_told();
            let kept = kept_out(&fx.db, &deny).await.unwrap();
            kept.judge(vec![id.clone()]).await.unwrap();
            assert!(kept.keeps(&id));
            assert_eq!(
                kept.note().as_deref(),
                Some("1 record is kept out by your deny list")
            );
        })
    })
    .unwrap();
}

#[test]
fn an_org_record_of_a_branch_a_line_or_a_pattern_is_shown() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, _) = fx().await;
            let org = records_folder(&fx, b, &["drgnx/AGENTS.md", "docs/specs/x.md"]).await;
            denies(&fx, b, &[org.join("private/notes.md")]);
            hub_note(&fx, "note:owns", json!({"owns": ["drgnx/crates/**"]})).await;
            let ids = [
                memory(&fx, "branch", Scope::Org, &["file:rel/0.1.0"]).await,
                memory(&fx, "line", Scope::Org, &["file:docs/specs/x.md:12"]).await,
                memory(&fx, "section", Scope::Org, &["file:drgnx/AGENTS.md#Tests"]).await,
                "note:owns".to_owned(),
            ];
            assert_eq!(judged(&fx, b, &ids).await, (Vec::new(), None));
        })
    })
    .unwrap();
}

#[test]
fn a_pattern_means_a_folder_that_ends_with_a_leading_part_of_it() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, _) = fx().await;
            let org = records_folder(&fx, b, &[]).await;
            let folder = org.join("forks/x/docs");
            file(b, &folder.join("private/a.md"));
            let entries = json!([{"kind": "folder", "path": folder}]);
            fx.entries(b, &json!({"version": 1, "entries": entries}).to_string());
            hub_note(&fx, "note:p", json!({"owns": ["docs/private/*.md"]})).await;
            let ids = ["note:p".to_owned()];
            assert_eq!(judged(&fx, b, &ids).await.0, ids.to_vec());
        })
    })
    .unwrap();
}

#[test]
fn a_locator_of_one_word_that_names_a_file_is_judged() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, _) = fx().await;
            let org = records_folder(&fx, b, &["secret.md"]).await;
            denies(&fx, b, &[org.join("secret.md")]);
            let locators = [
                "secret.md",
                "secret.md:12",
                "secret.md@abc1234",
                "The Art of Computer Programming, vol. 1",
                "https://example.org/a",
                "isbn:9780201896831",
                "example.org",
            ];
            let ids: Vec<String> = (0..locators.len()).map(|n| format!("note:{n}")).collect();
            for (id, locator) in ids.iter().zip(locators) {
                hub_note(&fx, id, json!({"locator": locator})).await;
            }
            assert_eq!(judged(&fx, b, &ids).await.0, ids[..3].to_vec());
        })
    })
    .unwrap();
}

#[test]
fn a_glob_of_the_dot_files_is_no_pattern_of_wildcards_alone() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, _) = fx().await;
            let org = records_folder(&fx, b, &[]).await;
            let folder = org.join("drgnx/vendor");
            file(b, &folder.join(".env"));
            let entries = json!([{"kind": "glob", "path": folder.join(".*")}]);
            fx.entries(b, &json!({"version": 1, "entries": entries}).to_string());
            let ids = [memory(&fx, "env", Scope::Org, &["file:.env"]).await];
            assert_eq!(judged(&fx, b, &ids).await.0, ids.to_vec());
        })
    })
    .unwrap();
}

#[test]
fn an_entry_in_a_linked_repository_names_its_files() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, _) = fx().await;
            let org = records_folder(&fx, b, &[]).await;
            let away = eitri::fs::canonicalize(b, fx.home.parent().unwrap())
                .unwrap()
                .join("away");
            let denied = away.join("vendor/docs/x.md");
            file(b, &denied);
            eitri::fs::create_dir_all(b, away.join(".git")).unwrap();
            eitri::fs::symlink(b, &away, org.join("linked")).unwrap();
            denies(&fx, b, &[denied]);
            let ids = [memory(&fx, "linked", Scope::Org, &["file:docs/x.md"]).await];
            assert_eq!(judged(&fx, b, &ids).await.0, ids.to_vec());
        })
    })
    .unwrap();
}
