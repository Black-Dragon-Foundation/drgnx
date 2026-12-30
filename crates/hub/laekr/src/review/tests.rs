//! test-pattern: real git in a temporary folder; the agents' calls are played on the list's own record calls

use super::{Shown, act, run, show, tell};
use crate::ops::{Call, Ops, Step};
use einherjar::history::Report;
use hattr::host::Boxed;
use runstav::methods::files::Privacy;
use runstav::methods::review::{
    CardFile, CardParams, KeepParams, NoUndo, ReviewFileParams, ReviewFilesParams, ReviewItem,
    ReviewUndoParams, ReviewWriter, RunState, StartParams, StopWhy, TurnUndo, UndoChoice,
};
use runstav::types::Id;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

fn run_on<F: std::future::Future>(f: F) -> F::Output {
    saman::Executor::new(2).unwrap().block_on(f)
}

/// Work with the files of a test, off the runtime's threads.
async fn blocking<T: Send + 'static>(f: impl FnOnce(&saman::Blocking) -> T + Send + 'static) -> T {
    crate::clock::blocking(f).await.unwrap()
}

/// The deny list of a test: the file names that are private.
#[derive(Default)]
struct Deny(Mutex<Vec<String>>);

impl Shown for Deny {
    fn privacy<'a>(&'a self, paths: Vec<PathBuf>) -> Boxed<'a, villa::Result<Vec<Privacy>>> {
        let denied = saman::lock(&self.0).clone();
        Box::pin(async move {
            Ok(paths
                .iter()
                .map(|p| match denied.iter().any(|d| p.ends_with(d)) {
                    true => Privacy::Denied,
                    false => Privacy::Normal,
                })
                .collect())
        })
    }
}

struct World {
    /// The writer's owner lives as long as this tree.
    tree: saman::tree::Tree,
    dir: tempfile::TempDir,
    ops: Arc<Ops>,
    deny: Deny,
    calls: u64,
}

/// The list in DIR, its writer's owner in TREE.
async fn open(tree: &saman::tree::Tree, dir: &Path) -> Arc<Ops> {
    Ops::open(
        &runstav::stores::Stores::under(dir),
        &urdr::disk::Disks::default(),
        eykt::snapshot::Checkpoints::unguarded(dir.join("states")),
        Arc::new(|_| {}),
        saman::ordered::Ordered::in_tree(tree, "operations-turns"),
    )
    .await
    .unwrap()
}

fn session() -> Id {
    Id::new("s1").unwrap()
}

impl World {
    async fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        let made = project.clone();
        blocking(move |b| eitri::fs::create_dir_all(b, &made).unwrap()).await;
        let tree = saman::tree::Tree::new("review-test", saman::tree::Mode::Together);
        let ops = open(&tree, dir.path()).await;
        World {
            tree,
            dir,
            ops,
            deny: Deny::default(),
            calls: 0,
        }
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("project")
    }

    async fn put(&self, path: &str, text: &str) {
        let (at, text) = (self.root().join(path), text.to_owned());
        blocking(move |b| eitri::fs::write(b, &at, text.as_bytes()).unwrap()).await;
    }

    async fn remove(&self, path: &str) {
        let at = self.root().join(path);
        blocking(move |b| eitri::fs::remove_file(b, &at).unwrap()).await;
    }

    async fn get(&self, path: &str) -> Option<String> {
        let at = self.root().join(path);
        blocking(move |b| eitri::fs::read_to_string(b, &at).ok()).await
    }

    async fn begin(&mut self, sid: &str, turn: u64) -> String {
        self.calls += 1;
        let call = format!("c{}", self.calls);
        let tree = self
            .ops
            .take_tree(&self.root(), sid, "start")
            .await
            .unwrap();
        self.ops
            .begin(Call {
                checkout: self.root(),
                session: sid.into(),
                name: if sid == "s1" { "Claude" } else { "Codex" }.into(),
                call: call.clone(),
                turn,
                entry: self.calls,
                tree: Some(tree),
                command: false,
            })
            .await
            .unwrap();
        call
    }

    async fn end(&self, sid: &str, call: &str, reports: Vec<Report>) {
        self.ops
            .end(Step {
                session: sid.into(),
                call: call.into(),
                reports,
                named: Vec::new(),
            })
            .await
            .unwrap();
    }

    /// One call of SID in turn TURN that writes TEXT to PATH (none: removes it).
    async fn call(&mut self, sid: &str, turn: u64, path: &str, text: Option<&str>) {
        let call = self.begin(sid, turn).await;
        match text {
            Some(text) => self.put(path, text).await,
            None => self.remove(path).await,
        }
        self.end(sid, &call, Vec::new()).await;
    }

    async fn card(&self, choice: UndoChoice) -> Vec<CardFile> {
        let p = CardParams {
            session: session(),
            choice,
        };
        show::card(&self.ops, &self.deny, &p).await.unwrap().files
    }

    /// Undoes PATH as the card of the session shows it now.
    async fn undo(&self, path: &str, also: bool) -> (Option<u64>, Option<NoUndo>) {
        let card = self.card(UndoChoice::Session).await;
        let file = card.iter().find(|f| f.path == path).expect("on the card");
        let also = match also {
            true => file.parts.iter().flat_map(|p| p.also.clone()).collect(),
            false => Vec::new(),
        };
        self.undo_item(item(file), also).await
    }

    /// Starts the undo of the card of CHOICE and waits for its end; the refusals.
    async fn run_undo(&self, choice: UndoChoice, also: Vec<u64>) -> Vec<NoUndo> {
        let card = self.card(choice.clone()).await;
        let params = StartParams {
            session: session(),
            choice,
            files: card.iter().map(item).collect(),
            also,
        };
        let answer = run::start(&self.ops, &self.deny, params).await.unwrap();
        let id = answer.operation.unwrap();
        let within = stund::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let state = run::state(&self.ops, &self.deny, id).await.unwrap();
            if matches!(state.run, RunState::Done { .. }) {
                return state.refused.into_iter().map(|r| r.refused).collect();
            }
            assert!(stund::Instant::now() < within, "{state:?}");
            tokio::task::yield_now().await;
        }
    }

    async fn undo_item(&self, item: ReviewItem, also: Vec<u64>) -> (Option<u64>, Option<NoUndo>) {
        let answer = act::undo(
            &self.ops,
            &self.deny,
            ReviewUndoParams {
                session: session(),
                path: item.path,
                hash: item.hash,
                parts: item.parts,
                name: item.name,
                also,
                with: Vec::new(),
            },
        )
        .await
        .unwrap();
        (
            answer.operation,
            answer.refused.into_iter().next().map(|r| r.refused),
        )
    }
}

fn item(file: &CardFile) -> ReviewItem {
    ReviewItem {
        path: file.path.clone(),
        hash: file.hash.clone(),
        parts: file.parts.iter().map(|p| p.now).collect(),
        name: file.name.as_ref().map(|_| true),
    }
}

#[test]
fn each_step_has_its_state_and_an_undo_writes_the_old_text() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "one\ntwo\n").await;
        w.call("s1", 1, "a.txt", Some("one\nTWO\n")).await;
        let card = w.card(UndoChoice::Session).await;
        assert_eq!(card.len(), 1);
        assert!(card[0].selected && !card[0].marks.mixed, "{card:?}");
        assert_eq!(card[0].parts[0].old, vec!["two\n".to_owned()]);
        assert_eq!(card[0].parts[0].before, vec!["one\n".to_owned()]);
        assert!(card[0].parts[0].behind.is_empty());
        let (op, refused) = w.undo("a.txt", false).await;
        assert!(op.is_some() && refused.is_none(), "{refused:?}");
        assert_eq!(w.get("a.txt").await.unwrap(), "one\ntwo\n");
    });
}

#[test]
fn an_undo_for_a_text_that_changed_writes_nothing() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "one\n").await;
        w.call("s1", 1, "a.txt", Some("agent\n")).await;
        let card = w.card(UndoChoice::Session).await;
        w.put("a.txt", "agent\nmine\n").await;
        let (op, refused) = w.undo_item(item(&card[0]), Vec::new()).await;
        assert_eq!((op, refused), (None, Some(NoUndo::Changed)));
        assert_eq!(w.get("a.txt").await.unwrap(), "agent\nmine\n");
    });
}

#[test]
fn my_later_lines_stay_and_a_yes_is_needed_when_i_changed_the_agents_line() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "a\nb\nc\nd\ne\n").await;
        w.call("s1", 1, "a.txt", Some("a\nB\nc\nd\ne\n")).await;
        w.put("a.txt", "a\nB\nc\nd\nmine\n").await;
        let (_, refused) = w.undo("a.txt", false).await;
        assert_eq!(refused, None);
        assert_eq!(w.get("a.txt").await.unwrap(), "a\nb\nc\nd\nmine\n");

        w.put("b.txt", "x\n").await;
        w.call("s1", 2, "b.txt", Some("agent\n")).await;
        w.put("b.txt", "mine over it\n").await;
        let (op, refused) = w.undo("b.txt", false).await;
        assert_eq!((op, refused), (None, Some(NoUndo::NewWriter)));
        assert_eq!(w.get("b.txt").await.unwrap(), "mine over it\n");
        let (op, refused) = w.undo("b.txt", true).await;
        assert!(op.is_some() && refused.is_none(), "{refused:?}");
        assert_eq!(w.get("b.txt").await.unwrap(), "x\n");
        // the text that went is kept
        let texts = show::kept_texts(&w.ops, Some("b.txt".into()))
            .await
            .unwrap();
        let body = show::kept_text(&w.ops, &w.deny, texts.texts[0].id)
            .await
            .unwrap();
        assert_eq!(body.text.as_deref(), Some("mine over it\n"));
    });
}

#[test]
fn undo_of_turn_1_asks_when_turn_2_changed_the_same_line() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "a\n").await;
        w.call("s1", 1, "a.txt", Some("one\n")).await;
        w.call("s1", 2, "a.txt", Some("two\n")).await;
        let card = w.card(UndoChoice::Turn { turn: 1 }).await;
        assert!(card[0].marks.mixed && !card[0].selected, "{card:?}");
        assert!(!card[0].parts[0].also.is_empty());
        let turn = UndoChoice::Turn { turn: 1 };
        let refused = w.run_undo(turn.clone(), Vec::new()).await;
        assert_eq!(refused, vec![NoUndo::NewWriter]);
        assert_eq!(w.get("a.txt").await.unwrap(), "two\n");
        let also = card[0].parts[0].also.clone();
        assert_eq!(w.run_undo(turn, also).await, Vec::new());
        assert_eq!(w.get("a.txt").await.unwrap(), "a\n");
    });
}

#[test]
fn an_undo_of_turn_2_writes_the_text_of_turn_1_and_its_take_back_the_text_of_turn_2() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "a\n").await;
        w.call("s1", 1, "a.txt", Some("one\n")).await;
        w.call("s1", 2, "a.txt", Some("two\n")).await;
        let turn = UndoChoice::Turn { turn: 2 };
        assert_eq!(w.run_undo(turn, Vec::new()).await, Vec::new());
        assert_eq!(w.get("a.txt").await.unwrap(), "one\n");
        let id = run::turns(&w.ops, "s1").await.unwrap().turns[1].undo;
        let TurnUndo::Undone { operation, .. } = id else {
            panic!("{id:?}");
        };
        act::take_back(&w.ops, operation, &[]).await.unwrap();
        assert_eq!(w.get("a.txt").await.unwrap(), "two\n");
    });
}

#[test]
fn undo_then_take_back_gives_the_same_bytes() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "a\nb\nc\n").await;
        w.call("s1", 1, "a.txt", Some("a\nB\nB2\nc\n")).await;
        let (op, _) = w.undo("a.txt", false).await;
        let back = act::take_back(&w.ops, op.unwrap(), &[]).await.unwrap();
        assert!(back.refused.is_empty() && back.ask.is_empty(), "{back:?}");
        assert_eq!(w.get("a.txt").await.unwrap(), "a\nB\nB2\nc\n");
        // and the part is open again
        assert_eq!(w.card(UndoChoice::Session).await.len(), 1);
    });
}

#[test]
fn take_back_after_a_later_change_asks() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "a\nb\nc\n").await;
        w.call("s1", 1, "a.txt", Some("a\nB\nc\n")).await;
        let (op, _) = w.undo("a.txt", false).await;
        w.put("a.txt", "a\nlater\nc\n").await;
        let back = act::take_back(&w.ops, op.unwrap(), &[]).await.unwrap();
        assert!(!back.ask.is_empty(), "{back:?}");
        assert_eq!(w.get("a.txt").await.unwrap(), "a\nlater\nc\n");
        let back = act::take_back(&w.ops, op.unwrap(), &back.ask)
            .await
            .unwrap();
        assert!(back.refused.is_empty() && back.ask.is_empty(), "{back:?}");
        assert_eq!(w.get("a.txt").await.unwrap(), "a\nB\nc\n");
    });
}

#[test]
fn a_new_file_goes_and_a_deleted_file_comes_back() {
    run_on(async {
        let mut w = World::new().await;
        w.put("old.txt", "keep me\n").await;
        w.call("s1", 1, "new.txt", Some("new\n")).await;
        w.call("s1", 1, "old.txt", None).await;
        assert!(w.undo("new.txt", false).await.1.is_none());
        assert!(w.undo("old.txt", false).await.1.is_none());
        assert_eq!(w.get("new.txt").await, None);
        assert_eq!(w.get("old.txt").await.unwrap(), "keep me\n");
    });
}

#[test]
fn an_undo_of_a_rename_keeps_my_later_edits_and_never_replaces_a_file() {
    run_on(async {
        let mut w = World::new().await;
        let text = "1\n2\n3\n4\n5\n6\n7\n8\n";
        w.put("a.txt", text).await;
        let call = w.begin("s1", 1).await;
        w.remove("a.txt").await;
        w.put("b.txt", text).await;
        w.end("s1", &call, Vec::new()).await;
        w.put("b.txt", &format!("{text}mine\n")).await;
        let card = w.card(UndoChoice::Session).await;
        let file = card.iter().find(|f| f.path == "b.txt").unwrap();
        assert_eq!(
            file.name.as_ref().map(|n| n.from.as_str()),
            Some("a.txt"),
            "{card:?}"
        );
        let name_only = ReviewItem {
            parts: Vec::new(),
            ..item(file)
        };

        // the old path is taken: nothing moves
        w.put("a.txt", "someone\n").await;
        let (_, refused) = w.undo_item(name_only.clone(), Vec::new()).await;
        assert_eq!(refused, Some(NoUndo::PlaceTaken));
        assert_eq!(w.get("a.txt").await.unwrap(), "someone\n");

        w.remove("a.txt").await;
        let (_, refused) = w.undo_item(name_only, Vec::new()).await;
        assert_eq!(refused, None);
        assert_eq!(w.get("a.txt").await.unwrap(), format!("{text}mine\n"));
        assert_eq!(w.get("b.txt").await, None);
    });
}

#[test]
fn keep_keeps_only_what_was_shown_and_an_undo_leaves_the_kept_change() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "a\nb\nc\nd\ne\n").await;
        w.call("s1", 1, "a.txt", Some("A\nb\nc\nd\ne\n")).await;
        let card = w.card(UndoChoice::Session).await;
        let kept = act::keep(
            &w.ops,
            &KeepParams {
                session: session(),
                items: vec![item(&card[0])],
            },
        )
        .await
        .unwrap();
        assert!(kept.keep.is_some() && kept.refused.is_empty(), "{kept:?}");
        w.call("s1", 2, "a.txt", Some("A\nb\nc\nd\nE\n")).await;
        assert!(w.undo("a.txt", false).await.1.is_none());
        assert_eq!(w.get("a.txt").await.unwrap(), "A\nb\nc\nd\ne\n");
    });
}

#[test]
fn a_change_between_two_steps_is_an_outside_change() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "a\nb\nc\nd\ne\n").await;
        w.call("s1", 1, "a.txt", Some("A\nb\nc\nd\ne\n")).await;
        w.put("a.txt", "A\nb\nc\nd\nmine\n").await;
        w.call("s1", 1, "a.txt", Some("A\nb\nC\nd\nmine\n")).await;
        let card = w.card(UndoChoice::Session).await;
        assert_eq!(card[0].parts.len(), 2, "{card:?}");
        let p = ReviewFileParams {
            session: session(),
            path: "a.txt".into(),
        };
        let text = show::file(&w.ops, &w.deny, &p).await.unwrap();
        assert!(
            text.parts
                .iter()
                .all(|p| !p.writers.contains(&ReviewWriter::Outside)),
            "{text:?}"
        );
        assert!(w.undo("a.txt", false).await.1.is_none());
        assert_eq!(w.get("a.txt").await.unwrap(), "a\nb\nc\nd\nmine\n");
    });
}

#[test]
fn overlapping_steps_never_own_a_change_alone() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "a\n").await;
        w.put("b.txt", "b\n").await;
        let one = w.begin("s1", 1).await;
        let two = w.begin("s2", 1).await;
        w.put("a.txt", "A\n").await;
        w.put("b.txt", "B\n").await;
        w.end("s1", &one, Vec::new()).await;
        w.end("s2", &two, Vec::new()).await;
        let card = w.card(UndoChoice::Session).await;
        assert!(
            card.iter().all(|f| f.marks.not_certain && !f.selected),
            "{card:?}"
        );
    });
}

#[test]
fn replace_all_is_explained_by_the_report() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "x\ny\n").await;
        let call = w.begin("s1", 1).await;
        w.put("a.txt", "z\ny\n").await;
        let report = Report {
            path: "a.txt".into(),
            edits: vec![(Some("x\n".into()), "z\n".into())],
            last: true,
        };
        w.end("s1", &call, vec![report]).await;
        let card = w.card(UndoChoice::Session).await;
        assert!(!card[0].marks.not_certain, "{card:?}");
    });
}

#[test]
fn bytes_in_a_state_are_exact_with_any_gitattributes() {
    run_on(async {
        let mut w = World::new().await;
        w.put(".gitattributes", "* text eol=crlf ident\n").await;
        w.put("a.txt", "$Id$\r\nb\r\n").await;
        w.call("s1", 1, "a.txt", Some("other\n")).await;
        assert!(w.undo("a.txt", false).await.1.is_none());
        assert_eq!(w.get("a.txt").await.unwrap(), "$Id$\r\nb\r\n");
    });
}

#[test]
fn a_private_file_gives_no_text_and_no_undo() {
    run_on(async {
        let mut w = World::new().await;
        w.put("notes.txt", "a\n").await;
        w.call("s1", 1, "notes.txt", Some("b\n")).await;
        saman::lock(&w.deny.0).push("notes.txt".into());
        let card = w.card(UndoChoice::Session).await;
        assert!(
            card[0].parts.is_empty() && card[0].hash.is_none(),
            "{card:?}"
        );
        assert_eq!(card[0].no_undo, Some(NoUndo::Private));
        let p = ReviewFileParams {
            session: session(),
            path: "notes.txt".into(),
        };
        assert!(show::file(&w.ops, &w.deny, &p).await.is_err());
    });
}

#[test]
fn an_undo_is_told_once_and_a_take_back_before_the_send_tells_nothing() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "a\n").await;
        w.call("s1", 1, "a.txt", Some("b\n")).await;
        let (op, _) = w.undo("a.txt", false).await;
        let (entries, note) = tell::note(&w.ops, &w.deny, "s1").await.unwrap().unwrap();
        assert!(note.contains("a.txt"), "{note}");
        // a send that failed keeps the line
        assert!(tell::note(&w.ops, &w.deny, "s1").await.unwrap().is_some());
        tell::sent(&w.ops, "s1", entries).await.unwrap();
        assert!(tell::note(&w.ops, &w.deny, "s1").await.unwrap().is_none());
        // told already: the take-back is told
        act::take_back(&w.ops, op.unwrap(), &[]).await.unwrap();
        let line = tell::telling(&w.ops, &w.deny, "s1").await.unwrap();
        assert!(line.put_back, "{line:?}");
        tell::untell(&w.ops, "s1", line.entries).await.unwrap();

        let (op, _) = w.undo("a.txt", false).await;
        act::take_back(&w.ops, op.unwrap(), &[]).await.unwrap();
        assert!(tell::note(&w.ops, &w.deny, "s1").await.unwrap().is_none());
    });
}

#[test]
fn a_file_made_private_before_the_send_is_not_named() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "a\n").await;
        w.call("s1", 1, "a.txt", Some("b\n")).await;
        w.undo("a.txt", false).await;
        saman::lock(&w.deny.0).push("a.txt".into());
        let (_, note) = tell::note(&w.ops, &w.deny, "s1").await.unwrap().unwrap();
        assert!(
            !note.contains("a.txt") && note.contains("a private file"),
            "{note}"
        );
    });
}

#[test]
fn an_undo_that_a_crash_stopped_shows_how_far_it_came() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "a\n").await;
        w.call("s1", 1, "a.txt", Some("b\n")).await;
        let card = w.card(UndoChoice::Session).await;
        let id = w
            .ops
            .put_run_for_test("s1", &w.root(), vec![item(&card[0])])
            .await;
        // the hub ends and a new one opens the list
        let spare = tempfile::tempdir().unwrap();
        std::mem::replace(&mut w.ops, open(&w.tree, spare.path()).await)
            .close()
            .await;
        w.ops = open(&w.tree, w.dir.path()).await;
        let state = run::state(&w.ops, &w.deny, id).await.unwrap();
        assert_eq!(state.choice, UndoChoice::Session);
        assert_eq!(state.files.len(), 1);
        assert!(state.files[0].path == "a.txt" && !state.files[0].private);
        // private is asked at each read
        saman::lock(&w.deny.0).push("a.txt".into());
        let now = run::state(&w.ops, &w.deny, id).await.unwrap();
        assert!(now.files[0].private, "{now:?}");
        assert_eq!(
            state.run,
            RunState::Stopped {
                done: 0,
                of: 1,
                why: StopWhy::Crash
            }
        );
        assert_eq!(run::runs(&w.ops, &w.deny).await.unwrap().runs.len(), 1);
        assert!(run::seen(&w.ops, id).await.unwrap());
        assert!(run::runs(&w.ops, &w.deny).await.unwrap().runs.is_empty());
        assert_eq!(w.get("a.txt").await.unwrap(), "b\n");
    });
}

#[test]
fn a_started_undo_runs_to_its_end_and_its_take_back_puts_all_files_back() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "a\n").await;
        w.put("b.txt", "b\n").await;
        w.call("s1", 1, "a.txt", Some("A\n")).await;
        w.call("s1", 1, "b.txt", Some("B\n")).await;
        let card = w.card(UndoChoice::Turn { turn: 1 }).await;
        let answer = run::start(
            &w.ops,
            &w.deny,
            StartParams {
                session: session(),
                choice: UndoChoice::Turn { turn: 1 },
                files: card.iter().map(item).collect(),
                also: Vec::new(),
            },
        )
        .await
        .unwrap();
        let id = answer.operation.unwrap();
        let within = stund::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let state = run::state(&w.ops, &w.deny, id).await.unwrap();
            if matches!(state.run, RunState::Done { .. }) {
                assert!(state.refused.is_empty(), "{state:?}");
                break;
            }
            assert!(stund::Instant::now() < within, "{state:?}");
            tokio::task::yield_now().await;
        }
        assert_eq!(w.get("a.txt").await.unwrap(), "a\n");
        assert_eq!(w.get("b.txt").await.unwrap(), "b\n");
        let turns = run::turns(&w.ops, "s1").await.unwrap().turns;
        assert!(
            matches!(turns[0].undo, TurnUndo::Undone { operation, .. } if operation == id),
            "{turns:?}"
        );
        act::take_back(&w.ops, id, &[]).await.unwrap();
        assert_eq!(w.get("a.txt").await.unwrap(), "A\n");
        assert_eq!(w.get("b.txt").await.unwrap(), "B\n");
    });
}

/// Its duration in the run's log is the cost of the review of a session with 300 files.
#[test]
fn the_review_of_300_files() {
    run_on(async {
        let mut w = World::new().await;
        for i in 0..300 {
            w.put(&format!("f{i}.txt"), "a\nb\nc\n").await;
        }
        let call = w.begin("s1", 1).await;
        for i in 0..300 {
            w.put(&format!("f{i}.txt"), "a\nB\nc\n").await;
        }
        w.end("s1", &call, Vec::new()).await;
        let p = ReviewFilesParams {
            session: session(),
            all: None,
        };
        let files = show::files(&w.ops, &w.deny, &p).await.unwrap();
        assert_eq!(files.files.len(), 300);
        assert_eq!(files.keepable, 0);
    });
}
