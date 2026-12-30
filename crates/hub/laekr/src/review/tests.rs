//! test-pattern: real git in a temporary folder; the agents' calls are played on the list's own record calls

use super::{Shown, act, run, show, tell};
use crate::ops::{Call, Ops, Step};
use einherjar::history::Report;
use hattr::host::Boxed;
use runstav::methods::files::Privacy;
use runstav::methods::review::{
    CardFile, CardParams, FileKind, KeepParams, LaterChange, NoUndo, PartState, ReviewFileParams,
    ReviewFiles, ReviewFilesParams, ReviewItem, ReviewPart, ReviewProof, ReviewText,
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
        (
            saman::ordered::Ordered::in_tree(tree, "operations-turns"),
            Arc::default(),
        ),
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

    /// The hub ends and starts again.
    async fn reopen(&mut self) {
        let old = std::mem::replace(
            &mut self.ops,
            open(&self.tree, &self.dir.path().join("spare")).await,
        );
        old.close().await;
        self.ops = open(&self.tree, self.dir.path()).await;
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

impl World {
    fn journals(&self) -> PathBuf {
        let stores = runstav::stores::Stores::under(self.dir.path());
        runstav::paths::file_journals_in(&stores.folder(runstav::stores::Kind::Streams))
    }

    /// The editor saves TEXT to PATH: its journal says so before the file is replaced.
    async fn save(&self, path: &str, text: &str) {
        let (at, text, journals) = (self.root().join(path), text.to_owned(), self.journals());
        blocking(move |b| {
            let doc = skra::doc_id_of(&at);
            let journal = skra::Journal::open(b, &journals, doc).unwrap();
            journal.base(b, doc, [0; 32], Some(&at)).unwrap();
            let hash = skra::content_hash(text.as_bytes());
            let segment = journal.saving(doc, None, hash, Vec::new()).unwrap();
            segment.sync(b).unwrap();
            eitri::fs::write(b, &at, text.as_bytes()).unwrap();
            journal.mark_saved(b, doc, None, Vec::new()).unwrap();
        })
        .await;
    }

    /// A window has typed text in PATH that is not saved.
    async fn type_in(&self, path: &str) {
        let (at, journals) = (self.root().join(path), self.journals());
        blocking(move |b| {
            let doc = skra::doc_id_of(&at);
            let journal = skra::Journal::open(b, &journals, doc).unwrap();
            let hash = skra::content_hash(&eitri::fs::read(b, &at).unwrap());
            journal.base(b, doc, hash, Some(&at)).unwrap();
            let typed = skra::Event {
                id: skra::EventId {
                    writer: skra::WriterId([1; 16]),
                    seq: 0,
                },
                parents: skra::Version::of(Vec::new()),
                task: None,
                time_ms: 1,
                op: skra::Op::Insert {
                    doc,
                    pos: 0,
                    text: "typed".into(),
                },
            };
            journal.append(b, &typed).unwrap();
            journal.sync(b).unwrap();
        })
        .await;
    }

    /// [`World::end`] of a call that named PATH.
    async fn end_named(&self, sid: &str, call: &str, path: &str) {
        self.ops
            .end(Step {
                session: sid.into(),
                call: call.into(),
                reports: Vec::new(),
                named: vec![path.into()],
            })
            .await
            .unwrap();
    }

    async fn paths(&self) -> Vec<String> {
        self.card(UndoChoice::Session)
            .await
            .into_iter()
            .map(|f| f.path)
            .collect()
    }

    async fn mode(&self, path: &str, mode: Option<u32>) -> u32 {
        let at = self.root().join(path);
        blocking(move |b| {
            use std::os::unix::fs::PermissionsExt;
            if let Some(mode) = mode {
                eitri::fs::set_permissions(b, &at, std::fs::Permissions::from_mode(mode)).unwrap();
            }
            eitri::fs::metadata(b, &at).unwrap().permissions().mode() & 0o777
        })
        .await
    }

    async fn link(&self, path: &str, to: Option<&str>) -> String {
        let (at, to) = (self.root().join(path), to.map(str::to_owned));
        blocking(move |b| {
            if let Some(to) = to {
                if eitri::fs::is_symlink(b, &at) {
                    eitri::fs::remove_file(b, &at).unwrap();
                }
                eitri::fs::symlink(b, to, &at).unwrap();
            }
            eitri::fs::read_link(b, &at)
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .await
    }
}

#[test]
fn my_saved_typing_is_never_in_the_review_of_an_agent() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "a\n").await;
        w.put("mine.txt", "m\n").await;
        w.save("mine.txt", "before\n").await;
        let call = w.begin("s1", 1).await;
        w.put("a.txt", "agent\n").await;
        w.save("mine.txt", "during\n").await;
        w.end("s1", &call, Vec::new()).await;
        w.save("mine.txt", "after\n").await;
        assert_eq!(w.paths().await, ["a.txt"]);
        assert_eq!(w.get("mine.txt").await.unwrap(), "after\n");

        // a file that the call named, and that I saved over in the step: it asks, and names me
        let call = w.begin("s1", 2).await;
        w.put("b.txt", "agent\n").await;
        w.save("b.txt", "agent\nmine\n").await;
        w.end_named("s1", &call, "b.txt").await;
        let card = w.card(UndoChoice::Session).await;
        let b = card
            .iter()
            .find(|f| f.path == "b.txt")
            .expect("on the card");
        assert!(b.marks.mixed && !b.selected, "{b:?}");
        assert!(b.parts[0].others.contains(&ReviewWriter::You), "{b:?}");
    });
}

#[test]
fn a_commit_of_another_agent_in_a_step_is_not_the_steps_change() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "a\n").await;
        w.put("b.txt", "b\n").await;
        let call = w.begin("s1", 1).await;
        w.put("a.txt", "agent\n").await;
        w.put("b.txt", "committed\n").await;
        w.ops
            .hub_wrote(&w.root(), vec!["b.txt".into()], "session:s2")
            .await
            .unwrap();
        w.end("s1", &call, Vec::new()).await;
        assert_eq!(w.paths().await, ["a.txt"]);
    });
}

#[test]
fn take_back_gives_back_every_edit_of_an_undo() {
    run_on(async {
        let mut w = World::new().await;
        let first = "1\n2\n3\n4\n5\n6\n7\n";
        let agent = "1\nB\n3\nD\n5\nF\n7\n";
        w.put("a.txt", first).await;
        w.call("s1", 1, "a.txt", Some(agent)).await;
        let (op, refused) = w.undo("a.txt", false).await;
        assert_eq!(refused, None);
        assert_eq!(w.get("a.txt").await.unwrap(), first);
        let back = act::take_back(&w.ops, &w.deny, op.unwrap(), &[])
            .await
            .unwrap();
        assert!(back.refused.is_empty() && back.ask.is_empty(), "{back:?}");
        assert_eq!(w.get("a.txt").await.unwrap(), agent);

        // and with my line added above, which does not ask
        let (op, _) = w.undo("a.txt", false).await;
        w.put("a.txt", &format!("mine\n{first}")).await;
        let back = act::take_back(&w.ops, &w.deny, op.unwrap(), &[])
            .await
            .unwrap();
        assert!(back.refused.is_empty() && back.ask.is_empty(), "{back:?}");
        assert_eq!(w.get("a.txt").await.unwrap(), format!("mine\n{agent}"));
    });
}

#[test]
fn the_line_of_a_turn_shows_an_undo_that_was_made_in_the_review() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "a\n").await;
        w.call("s1", 1, "a.txt", Some("b\n")).await;
        let (op, _) = w.undo("a.txt", false).await;
        let turns = run::turns(&w.ops, "s1").await.unwrap().turns;
        assert_eq!(
            turns[0].undo,
            TurnUndo::Undone {
                operation: op.unwrap(),
                one: true
            }
        );
        act::take_back(&w.ops, &w.deny, op.unwrap(), &[])
            .await
            .unwrap();
        let turns = run::turns(&w.ops, "s1").await.unwrap().turns;
        assert_eq!(turns[0].undo, TurnUndo::Can);
    });
}

/// A text that has a secret, made here so that no file of the project has one.
fn secret_text() -> String {
    format!("key = xox{}-0123456789abcdef\n", "b")
}

#[test]
fn an_undo_that_needs_a_copy_of_a_secret_is_refused_and_says_why() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "a\n").await;
        w.call("s1", 1, "a.txt", Some("agent\n")).await;
        let mine = secret_text();
        w.put("a.txt", &mine).await;
        let card = w.card(UndoChoice::Session).await;
        assert_eq!(card[0].no_undo, Some(NoUndo::SecretText), "{card:?}");
        let (op, refused) = w.undo("a.txt", true).await;
        assert_eq!((op, refused), (None, Some(NoUndo::SecretText)));
        assert_eq!(w.get("a.txt").await.unwrap(), mine);

        // the agent's own lines: undone, with no kept text, not in the list, and not to take back
        w.put("s.txt", "s\n").await;
        w.call("s1", 2, "s.txt", Some(&mine)).await;
        let card = w.card(UndoChoice::Session).await;
        let s = card
            .iter()
            .find(|f| f.path == "s.txt")
            .expect("on the card");
        assert!(s.parts[0].no_take_back, "{s:?}");
        let params = ReviewFilesParams {
            session: session(),
            all: None,
        };
        let files = show::files(&w.ops, &w.deny, &params).await.unwrap();
        assert!(files.files[0].no_take_back, "{files:?}");
        let (op, refused) = w.undo("s.txt", false).await;
        assert_eq!(refused, None);
        for undo in w.ops.undos().await.unwrap() {
            assert!(undo.data.replaced.is_empty() && undo.data.not_kept);
        }
        assert!(
            show::kept_texts(&w.ops, Some("s.txt".into()))
                .await
                .unwrap()
                .texts
                .is_empty()
        );
        let back = act::take_back(&w.ops, &w.deny, op.unwrap(), &[])
            .await
            .unwrap();
        assert_eq!(back.refused[0].refused, NoUndo::NotKept, "{back:?}");
        assert!(back.ask.is_empty() && back.operation.is_none(), "{back:?}");
        assert_eq!(w.get("s.txt").await.unwrap(), "s\n");
    });
}

#[test]
fn an_undo_of_a_binary_file_with_a_secret_says_why() {
    run_on(async {
        let mut w = World::new().await;
        w.put("b.bin", "a\n").await;
        let mine = format!("{}\0", secret_text());
        w.call("s1", 1, "b.bin", Some(&mine)).await;
        let card = w.card(UndoChoice::Session).await;
        assert_eq!(card[0].no_undo, Some(NoUndo::SecretText), "{card:?}");
        let (op, refused) = w.undo("b.bin", false).await;
        assert_eq!((op, refused), (None, Some(NoUndo::SecretText)));
        assert_eq!(w.get("b.bin").await.unwrap(), mine);
    });
}

#[test]
fn a_file_that_held_a_secret_before_the_agent_has_no_undo_and_says_why() {
    run_on(async {
        let mut w = World::new().await;
        let before = format!("{}one\n", secret_text());
        w.put("c.txt", &before).await;
        // the agent changes another line, so the secret stays; then takes it out
        let kept = before.replace("one", "two");
        w.call("s1", 1, "c.txt", Some(&kept)).await;
        let card = w.card(UndoChoice::Session).await;
        assert_eq!(card[0].no_undo, Some(NoUndo::SecretText), "{card:?}");
        w.call("s1", 2, "c.txt", Some("two\n")).await;
        let card = w.card(UndoChoice::Session).await;
        assert_eq!(card[0].no_undo, Some(NoUndo::SecretText), "{card:?}");
        let (op, refused) = w.undo("c.txt", true).await;
        assert_eq!((op, refused), (None, Some(NoUndo::SecretText)));
        assert_eq!(w.get("c.txt").await.unwrap(), "two\n");
    });
}

#[test]
fn a_take_back_refuses_a_change_that_its_question_did_not_name() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "a\n").await;
        w.call("s1", 1, "a.txt", Some("b\n")).await;
        let (op, _) = w.undo("a.txt", false).await;
        // a change of the line, after a question that named none
        w.put("a.txt", "mine\n").await;
        let undo = w.ops.undos().await.unwrap().remove(0);
        assert_eq!(undo.id, op.unwrap());
        let refused = act::back_one(&w.ops, &w.root(), &undo, &[]).await.unwrap();
        assert_eq!(refused, Err(NoUndo::Changed));
        assert_eq!(w.get("a.txt").await.unwrap(), "mine\n");
    });
}

#[test]
fn a_step_that_was_open_when_the_hub_ended_is_never_the_agents() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "a\n").await;
        w.call("s1", 1, "a.txt", Some("agent\n")).await;
        w.put("mine.txt", "m\n").await;
        let call = w.begin("s1", 2).await;
        w.put("mine.txt", "mine\n").await;
        w.reopen().await;
        w.end("s1", &call, Vec::new()).await;
        assert_eq!(w.paths().await, ["a.txt"]);
    });
}

#[test]
fn what_the_hub_wrote_without_saying_which_bytes_is_unsure() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "a\n").await;
        w.put("b.txt", "b\n").await;
        let call = w.begin("s1", 1).await;
        w.put("a.txt", "agent\n").await;
        let writing = w.ops.writing(&w.root().join("b.txt"));
        w.put("b.txt", "other\n").await;
        drop(writing);
        w.end("s1", &call, Vec::new()).await;
        let card = w.card(UndoChoice::Session).await;
        let chosen: Vec<_> = card.iter().map(|f| (&*f.path, f.selected)).collect();
        assert_eq!(chosen, [("a.txt", true), ("b.txt", false)], "{card:?}");
    });
}

#[test]
fn nothing_is_written_when_the_copy_cannot_be_kept() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "a\n").await;
        w.call("s1", 1, "a.txt", Some("b\n")).await;
        // a file where the folder of the kept copies has to be
        let repo = eykt::snapshot::repo_of(&w.dir.path().join("states"), &w.root());
        blocking(move |b| {
            eitri::fs::write(b, repo.join("refs/drgnx/kept"), b"in the way").unwrap()
        })
        .await;
        let (op, refused) = w.undo("a.txt", false).await;
        assert_eq!(op, None);
        assert!(matches!(refused, Some(NoUndo::Io { .. })), "{refused:?}");
        assert_eq!(w.get("a.txt").await.unwrap(), "b\n");
    });
}

#[test]
fn a_change_of_permissions_is_a_part_that_goes_back() {
    run_on(async {
        let mut w = World::new().await;
        w.put("run.sh", "a\n").await;
        w.mode("run.sh", Some(0o644)).await;
        let call = w.begin("s1", 1).await;
        w.mode("run.sh", Some(0o755)).await;
        w.end("s1", &call, Vec::new()).await;
        let card = w.card(UndoChoice::Session).await;
        assert_eq!(card[0].kind, FileKind::Mode, "{card:?}");
        assert!(card[0].parts[0].mode.is_some());
        let (op, refused) = w.undo("run.sh", false).await;
        assert_eq!(refused, None);
        assert_eq!(w.mode("run.sh", None).await, 0o644);
        act::take_back(&w.ops, &w.deny, op.unwrap(), &[])
            .await
            .unwrap();
        assert_eq!(w.mode("run.sh", None).await, 0o755);
        assert_eq!(w.get("run.sh").await.unwrap(), "a\n");
    });
}

#[test]
fn a_write_of_a_link_that_fails_leaves_what_stood_there() {
    run_on(async {
        let w = World::new().await;
        w.link("l", Some("a")).await;
        w.put("f", "text\n").await;
        // no file system takes a target this long
        let long = act::Put {
            bytes: Some(vec![b'x'; 5000]),
            link: true,
        };
        for (path, seen) in [("l", "a"), ("f", "text\n")] {
            let seen = Some(seen.as_bytes().to_vec());
            let done = act::place(&w.root(), path, seen, long.clone(), None)
                .await
                .unwrap();
            assert!(done.is_err(), "{done:?}");
        }
        assert_eq!(w.link("l", None).await, "a");
        assert_eq!(w.get("f").await.unwrap(), "text\n");
        // a file takes the place of a link, and nothing is written through it
        w.put("a", "target\n").await;
        let file = act::Put {
            bytes: Some(b"file\n".to_vec()),
            link: false,
        };
        let done = act::place(&w.root(), "l", Some(b"a".to_vec()), file, None)
            .await
            .unwrap();
        assert_eq!(done, Ok(()));
        assert_eq!(w.get("l").await.unwrap(), "file\n");
        assert_eq!(w.get("a").await.unwrap(), "target\n");
    });
}

#[test]
fn a_changed_link_is_a_part_that_goes_back() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a", "a\n").await;
        w.put("b", "b\n").await;
        w.link("l", Some("a")).await;
        let call = w.begin("s1", 1).await;
        w.link("l", Some("b")).await;
        w.end("s1", &call, Vec::new()).await;
        let card = w.card(UndoChoice::Session).await;
        assert_eq!(card[0].kind, FileKind::Link, "{card:?}");
        let (op, refused) = w.undo("l", false).await;
        assert_eq!(refused, None);
        assert_eq!(w.link("l", None).await, "a");
        // neither target was written through the link
        assert_eq!(w.get("b").await.unwrap(), "b\n");
        act::take_back(&w.ops, &w.deny, op.unwrap(), &[])
            .await
            .unwrap();
        assert_eq!(w.link("l", None).await, "b");
        assert_eq!(w.get("a").await.unwrap(), "a\n");
    });
}

#[test]
fn the_card_says_that_a_window_has_text_that_is_not_saved() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "a\n").await;
        w.call("s1", 1, "a.txt", Some("b\n")).await;
        assert!(!w.card(UndoChoice::Session).await[0].unsaved);
        w.type_in("a.txt").await;
        assert!(w.card(UndoChoice::Session).await[0].unsaved);
    });
}

/// One act of a random history of one file, by two agents and me.
#[derive(Clone, Debug)]
enum Act {
    /// Writer W (0: me, saved in the editor) replaces DEL lines at AT by INS new lines.
    Write {
        w: u8,
        at: usize,
        del: usize,
        ins: usize,
    },
    Keep,
    /// Claude's review undoes one part, with a yes to its question.
    Undo(usize),
    /// The last undo is taken back, with a yes to its question.
    TakeBack,
    /// A call of the other agent starts and runs on, or ends.
    Begin,
    End,
    /// A line goes in at this place, with no record of who wrote it.
    Unrecorded(usize),
}

fn act() -> impl proptest::strategy::Strategy<Value = Act> {
    use proptest::prelude::*;
    prop_oneof![
        5 => (0u8..3, 0usize..8, 0usize..3, 0usize..3)
            .prop_map(|(w, at, del, ins)| Act::Write { w, at, del, ins }),
        1 => Just(Act::Keep),
        2 => (0usize..4).prop_map(Act::Undo),
        2 => Just(Act::TakeBack),
        1 => Just(Act::Begin),
        1 => Just(Act::End),
        2 => (0usize..8).prop_map(Act::Unrecorded),
    ]
}

impl World {
    async fn review(&self) -> Option<ReviewText> {
        let p = ReviewFileParams {
            session: session(),
            path: "f.txt".into(),
        };
        show::file(&self.ops, &self.deny, &p).await.ok()
    }

    async fn kept(&self) -> String {
        let mut all = String::new();
        for t in show::kept_texts(&self.ops, None).await.unwrap().texts {
            let body = show::kept_text(&self.ops, &self.deny, t.id).await.unwrap();
            all.push_str(&body.text.unwrap_or_default());
        }
        all
    }
}

/// The lines that are not Claude's.
fn others(text: &str) -> Vec<String> {
    text.split_inclusive('\n')
        .filter(|l| !l.starts_with("w1-"))
        .map(str::to_owned)
        .collect()
}

fn kept_parts(review: &Option<ReviewText>) -> Vec<String> {
    review
        .iter()
        .flat_map(|r| &r.parts)
        .filter(|p| matches!(p.state, PartState::Kept { .. }))
        .map(|p| p.text.concat())
        .collect()
}

async fn play(acts: Vec<Act>) {
    let mut w = World::new().await;
    let start: String = (0..8).map(|i| format!("s{i}\n")).collect();
    w.put("f.txt", &start).await;
    w.call("s1", 1, "f.txt", Some(&format!("w1-0\n{start}")))
        .await;
    let (mut next, mut turn) = (0, 1);
    // the last undo, the text before it while nothing else was done, and the lines that it brought back
    let mut last: Option<(u64, Option<String>, Vec<String>)> = None;
    // a call of the other agent that runs
    let mut running: Option<String> = None;
    for a in acts {
        let was = w.get("f.txt").await.unwrap_or_default();
        let kept_before = kept_parts(&w.review().await);
        // the lines that a take-back removes again: the chosen agent had removed them before its undo
        let mut removed_again = Vec::new();
        match a {
            Act::Write {
                w: who,
                at,
                del,
                ins,
            } => {
                let mut lines: Vec<String> = was.split_inclusive('\n').map(str::to_owned).collect();
                let at = at.min(lines.len());
                let to = (at + del).min(lines.len());
                let new: Vec<String> = (0..ins)
                    .map(|_| {
                        next += 1;
                        format!("w{who}-{next}\n")
                    })
                    .collect();
                lines.splice(at..to, new);
                let text = lines.concat();
                turn += 1;
                match who {
                    0 => w.save("f.txt", &text).await,
                    1 => w.call("s1", turn, "f.txt", Some(&text)).await,
                    _ => w.call("s2", turn, "f.txt", Some(&text)).await,
                }
                if let Some((_, before, _)) = &mut last {
                    *before = None;
                }
            }
            Act::Keep => {
                let Some(review) = w.review().await else {
                    continue;
                };
                let parts: Vec<_> = review
                    .parts
                    .iter()
                    .filter(|p| p.state == PartState::Open)
                    .map(|p| p.now)
                    .collect();
                let item = ReviewItem {
                    path: "f.txt".into(),
                    hash: review.hash,
                    parts,
                    name: None,
                };
                let params = KeepParams {
                    session: session(),
                    items: vec![item],
                };
                act::keep(&w.ops, &params).await.unwrap();
            }
            Act::Undo(n) => {
                let Some(review) = w.review().await else {
                    continue;
                };
                let open: Vec<&ReviewPart> = review
                    .parts
                    .iter()
                    .filter(|p| p.state == PartState::Open)
                    .collect();
                let Some(part) = open.get(n % open.len().max(1)) else {
                    continue;
                };
                let item = ReviewItem {
                    path: "f.txt".into(),
                    hash: review.hash.clone(),
                    parts: vec![part.now],
                    name: None,
                };
                let can = review.no_undo.is_none() && part.proof != ReviewProof::NoState;
                let (op, refused) = w.undo_item(item, part.also.clone()).await;
                // the page was read just now: what it offers is done
                assert!(!can || op.is_some(), "{refused:?} of {was:?}: {review:?}");
                if let Some(op) = op {
                    let mut brought = others(&w.get("f.txt").await.unwrap_or_default());
                    brought.retain(|line| !was.contains(line.as_str()));
                    last = Some((op, Some(was.clone()), brought));
                }
            }
            Act::Begin => {
                if running.is_none() {
                    turn += 1;
                    running = Some(w.begin("s2", turn).await);
                }
            }
            Act::End => {
                if let Some(call) = running.take() {
                    w.end("s2", &call, Vec::new()).await;
                }
            }
            Act::Unrecorded(at) => {
                let mut lines: Vec<String> = was.split_inclusive('\n').map(str::to_owned).collect();
                next += 1;
                lines.insert(at.min(lines.len()), format!("w9-{next}\n"));
                w.put("f.txt", &lines.concat()).await;
                if let Some((_, before, _)) = &mut last {
                    *before = None;
                }
            }
            Act::TakeBack => {
                let Some((op, before, brought)) = last.take() else {
                    continue;
                };
                removed_again = brought;
                let mut back = act::take_back(&w.ops, &w.deny, op, &[]).await.unwrap();
                if !back.ask.is_empty() {
                    back = act::take_back(&w.ops, &w.deny, op, &back.ask)
                        .await
                        .unwrap();
                }
                // undo and take back, with nothing between: the same bytes
                if let Some(before) = before
                    && back.refused.is_empty()
                {
                    assert_eq!(w.get("f.txt").await.unwrap_or_default(), before);
                }
            }
        }
        if matches!(a, Act::Undo(_) | Act::TakeBack) {
            let now = w.get("f.txt").await.unwrap_or_default();
            let kept = w.kept().await;
            // no line of mine or of the other agent goes without a kept text
            for line in others(&was)
                .into_iter()
                .filter(|l| !removed_again.contains(l))
            {
                assert!(
                    now.contains(&line) || kept.contains(&line),
                    "{a:?}: {line:?} is lost: {was:?} -> {now:?}"
                );
            }
            // a kept part stays as it was
            for text in &kept_before {
                assert!(
                    now.contains(text.as_str()) || kept.contains(text.as_str()),
                    "{a:?}: a kept part went: {text:?} of {was:?} -> {now:?}"
                );
            }
        }
    }
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(24))]

    /// Saves, two agents, keeps, undos of single parts, take-backs, a call that runs on and writes that no record
    /// has yet, in any order.
    #[test]
    fn no_line_goes_without_a_question_and_a_kept_text(
        acts in proptest::collection::vec(act(), 1..12),
    ) {
        run_on(play(acts));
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

/// ITEM as a caller would send it who read the file's text now but the parts of before.
async fn with_hash_of_now(w: &World, mut it: ReviewItem) -> ReviewItem {
    let now = w.get(&it.path).await.unwrap();
    it.hash = Some(show::hex(eitri::safe::id(now.as_bytes())));
    it
}

const LINES: &str = "one\ntwo\nc\nd\ne\n";
const AGENTS: &str = "one\nTWO\nc\nd\ne\n";
const SAVED: &str = "one\nTWO\nc\nd\ne\nmine";

#[test]
fn an_undo_never_writes_over_a_save_that_an_open_step_keeps_from_the_list() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", LINES).await;
        w.call("s1", 1, "a.txt", Some(AGENTS)).await;
        let card = w.card(UndoChoice::Session).await;
        let open = w.begin("s2", 1).await;
        w.save("a.txt", SAVED).await;
        // no page shows the old text as the text of now
        let shown = w.card(UndoChoice::Session).await;
        assert!(shown[0].parts.is_empty(), "{shown:?}");
        assert_eq!(shown[0].no_undo, Some(NoUndo::StepRuns));
        let p = ReviewFileParams {
            session: session(),
            path: "a.txt".into(),
        };
        let page = show::file(&w.ops, &w.deny, &p).await.unwrap();
        assert!(page.parts.is_empty(), "{page:?}");
        assert_eq!(page.no_undo, Some(NoUndo::StepRuns));
        let it = with_hash_of_now(&w, item(&card[0])).await;
        let (op, refused) = w.undo_item(it, Vec::new()).await;
        assert_eq!((op, refused), (None, Some(NoUndo::StepRuns)));
        assert_eq!(w.get("a.txt").await.unwrap(), SAVED);
        w.end("s2", &open, Vec::new()).await;
        let (op, refused) = w.undo("a.txt", true).await;
        assert!(op.is_some(), "{refused:?}");
        assert_eq!(w.get("a.txt").await.unwrap(), "one\ntwo\nc\nd\ne\nmine");
    });
}

#[test]
fn a_take_back_never_writes_over_a_save_that_an_open_step_keeps_from_the_list() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", LINES).await;
        w.call("s1", 1, "a.txt", Some(AGENTS)).await;
        let op = w.undo("a.txt", false).await.0.unwrap();
        let open = w.begin("s2", 1).await;
        let saved = format!("{LINES}mine\n");
        w.save("a.txt", &saved).await;
        let back = act::take_back(&w.ops, &w.deny, op, &[]).await.unwrap();
        assert_eq!(back.refused[0].refused, NoUndo::StepRuns, "{back:?}");
        assert_eq!(w.get("a.txt").await.unwrap(), saved);
        w.end("s2", &open, Vec::new()).await;
        let back = act::take_back(&w.ops, &w.deny, op, &[]).await.unwrap();
        assert!(back.refused.is_empty() && back.ask.is_empty(), "{back:?}");
        assert_eq!(w.get("a.txt").await.unwrap(), format!("{AGENTS}mine\n"));
    });
}

#[test]
fn an_undo_of_a_rename_leaves_text_that_an_open_step_keeps_from_the_list() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", LINES).await;
        let call = w.begin("s1", 1).await;
        w.remove("a.txt").await;
        w.put("b.txt", LINES).await;
        w.end("s1", &call, Vec::new()).await;
        let card = w.card(UndoChoice::Session).await;
        let file = card.iter().find(|f| f.path == "b.txt").unwrap();
        let _open = w.begin("s2", 1).await;
        w.save("b.txt", SAVED).await;
        let it = with_hash_of_now(&w, item(file)).await;
        let (op, refused) = w.undo_item(it, Vec::new()).await;
        assert_eq!((op, refused), (None, Some(NoUndo::StepRuns)));
        assert_eq!(w.get("b.txt").await.unwrap(), SAVED);
        assert_eq!(w.get("a.txt").await, None);
    });
}

#[test]
fn an_undo_of_a_whole_file_leaves_bytes_that_an_open_step_keeps_from_the_list() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.bin", "\0one").await;
        w.call("s1", 1, "a.bin", Some("\0two")).await;
        let card = w.card(UndoChoice::Session).await;
        let _open = w.begin("s2", 1).await;
        w.put("a.bin", "\0mine").await;
        let it = with_hash_of_now(&w, item(&card[0])).await;
        let (op, refused) = w.undo_item(it, Vec::new()).await;
        assert_eq!((op, refused), (None, Some(NoUndo::StepRuns)));
        assert_eq!(w.get("a.bin").await.unwrap(), "\0mine");
    });
}

#[test]
fn a_run_undoes_the_other_files_and_leaves_the_one_with_unrecorded_text() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", LINES).await;
        w.put("b.txt", LINES).await;
        w.call("s1", 1, "a.txt", Some(AGENTS)).await;
        w.call("s1", 1, "b.txt", Some(AGENTS)).await;
        let card = w.card(UndoChoice::Session).await;
        let _open = w.begin("s2", 1).await;
        w.save("b.txt", SAVED).await;
        let mut files: Vec<ReviewItem> = card.iter().map(item).collect();
        for it in &mut files {
            *it = with_hash_of_now(&w, it.clone()).await;
        }
        let params = StartParams {
            session: session(),
            choice: UndoChoice::Session,
            files,
            also: Vec::new(),
        };
        let answer = run::start(&w.ops, &w.deny, params).await.unwrap();
        let id = answer.operation.unwrap();
        let within = stund::Instant::now() + std::time::Duration::from_secs(60);
        let state = loop {
            let state = run::state(&w.ops, &w.deny, id).await.unwrap();
            if matches!(state.run, RunState::Done { .. }) {
                break state;
            }
            assert!(stund::Instant::now() < within, "{state:?}");
            tokio::task::yield_now().await;
        };
        assert_eq!(state.refused.len(), 1, "{state:?}");
        assert_eq!(state.refused[0].refused, NoUndo::StepRuns);
        assert_eq!(w.get("a.txt").await.unwrap(), LINES);
        assert_eq!(w.get("b.txt").await.unwrap(), SAVED);
    });
}

/// The hub ends after the write of a file and before the entry of its operation.
async fn end_before_the_entry(w: &mut World, undo: ReviewItem) {
    w.ops
        .no_entry
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let p = ReviewUndoParams {
        session: session(),
        path: undo.path,
        hash: undo.hash,
        parts: undo.parts,
        name: undo.name,
        also: Vec::new(),
        with: Vec::new(),
    };
    act::undo(&w.ops, &w.deny, p).await.unwrap_err();
    w.reopen().await;
}

#[test]
fn a_file_that_was_written_when_the_hub_ended_has_its_undo_and_its_take_back() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", LINES).await;
        w.call("s1", 1, "a.txt", Some(AGENTS)).await;
        let card = w.card(UndoChoice::Session).await;
        end_before_the_entry(&mut w, item(&card[0])).await;
        assert_eq!(w.get("a.txt").await.unwrap(), LINES);
        let texts = show::kept_texts(&w.ops, None).await.unwrap().texts;
        assert_eq!(texts.len(), 1, "{texts:?}");
        let back = act::take_back(&w.ops, &w.deny, texts[0].operation, &[])
            .await
            .unwrap();
        assert!(back.refused.is_empty() && back.ask.is_empty(), "{back:?}");
        assert_eq!(w.get("a.txt").await.unwrap(), AGENTS);
    });
}

#[test]
fn a_run_that_the_hub_left_after_a_write_counts_that_file_as_done() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", LINES).await;
        w.call("s1", 1, "a.txt", Some(AGENTS)).await;
        let card = w.card(UndoChoice::Session).await;
        w.ops
            .no_entry
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let params = StartParams {
            session: session(),
            choice: UndoChoice::Session,
            files: card.iter().map(item).collect(),
            also: Vec::new(),
        };
        let id = run::start(&w.ops, &w.deny, params)
            .await
            .unwrap()
            .operation
            .unwrap();
        let within = stund::Instant::now() + std::time::Duration::from_secs(60);
        while matches!(
            run::state(&w.ops, &w.deny, id).await.unwrap().run,
            RunState::Running { .. }
        ) {
            assert!(stund::Instant::now() < within);
            tokio::task::yield_now().await;
        }
        // the run's task holds the list until it has ended
        while Arc::strong_count(&w.ops) > 1 {
            assert!(stund::Instant::now() < within);
            tokio::task::yield_now().await;
        }
        w.reopen().await;
        run::resume(&w.ops, &w.deny, id).await.unwrap();
        let state = loop {
            let state = run::state(&w.ops, &w.deny, id).await.unwrap();
            if matches!(state.run, RunState::Done { .. }) {
                break state;
            }
            assert!(stund::Instant::now() < within, "{state:?}");
            tokio::task::yield_now().await;
        };
        assert!(state.refused.is_empty(), "{state:?}");
        assert_eq!(w.get("a.txt").await.unwrap(), LINES);
    });
}

#[test]
fn a_forgotten_text_goes_from_the_lines_of_an_undo_when_no_copy_is_left() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "one\n").await;
        w.call("s1", 1, "a.txt", Some("one\nabc-marker\n")).await;
        w.undo("a.txt", false).await.0.unwrap();
        let repo = eykt::snapshot::repo_of(&w.dir.path().join("states"), &w.root());
        blocking(move |b| eitri::fs::remove_dir_all(b, &repo).unwrap()).await;
        let text = || hulda::Secret::new("abc-marker".to_owned());
        let had = crate::streams::forget::in_copies(&w.ops, text(), true)
            .await
            .unwrap();
        assert_eq!(had, [w.root().join("a.txt")]);
        let left = crate::streams::forget::in_copies(&w.ops, text(), false)
            .await
            .unwrap();
        assert!(left.is_empty(), "{left:?}");
    });
}

#[test]
fn a_text_that_is_forgotten_goes_from_the_copies_and_the_lines_of_an_undo() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "one\n").await;
        w.call("s1", 1, "a.txt", Some("one\nabc-marker\n")).await;
        let op = w.undo("a.txt", false).await.0.unwrap();
        let text = || hulda::Secret::new("abc-marker".to_owned());
        let had = crate::streams::forget::in_copies(&w.ops, text(), false)
            .await
            .unwrap();
        assert_eq!(had, [w.root().join("a.txt")]);
        crate::streams::forget::in_copies(&w.ops, text(), true)
            .await
            .unwrap();
        let left = crate::streams::forget::in_copies(&w.ops, text(), false)
            .await
            .unwrap();
        assert!(left.is_empty(), "{left:?}");
        assert!(
            show::kept_texts(&w.ops, None)
                .await
                .unwrap()
                .texts
                .is_empty()
        );
        let back = act::take_back(&w.ops, &w.deny, op, &[]).await.unwrap();
        assert_eq!(back.refused[0].refused, NoUndo::NotKept, "{back:?}");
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
        assert_eq!(w.take_back_run(operation).await, Vec::new());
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
        let back = act::take_back(&w.ops, &w.deny, op.unwrap(), &[])
            .await
            .unwrap();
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
        let back = act::take_back(&w.ops, &w.deny, op.unwrap(), &[])
            .await
            .unwrap();
        assert!(!back.ask.is_empty(), "{back:?}");
        assert_eq!(w.get("a.txt").await.unwrap(), "a\nlater\nc\n");
        let back = act::take_back(&w.ops, &w.deny, op.unwrap(), &back.ask)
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
        act::take_back(&w.ops, &w.deny, op.unwrap(), &[])
            .await
            .unwrap();
        let line = tell::telling(&w.ops, &w.deny, "s1").await.unwrap();
        assert!(line.put_back, "{line:?}");
        tell::untell(&w.ops, "s1", line.entries).await.unwrap();

        let (op, _) = w.undo("a.txt", false).await;
        act::take_back(&w.ops, &w.deny, op.unwrap(), &[])
            .await
            .unwrap();
        assert!(tell::note(&w.ops, &w.deny, "s1").await.unwrap().is_none());
    });
}

#[test]
fn a_failed_send_keeps_the_line() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "a\n").await;
        w.call("s1", 1, "a.txt", Some("b\n")).await;
        w.undo("a.txt", false).await;
        let (entries, _) = tell::note(&w.ops, &w.deny, "s1").await.unwrap().unwrap();
        // the send failed: nothing is removed
        let (again, _) = tell::note(&w.ops, &w.deny, "s1").await.unwrap().unwrap();
        assert_eq!(again, entries);
        // the message was written with what it told, and the hub stopped before the entries went
        let mut queue = fylgja::queue::Queue::default();
        queue.note_told(&entries);
        tell::sent(&w.ops, "s1", queue.told()).await.unwrap();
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
        let back = act::take_back(&w.ops, &w.deny, id, &[]).await.unwrap();
        let back = back.operation.unwrap();
        assert_ne!(back, id, "a run of its own");
        let within = stund::Instant::now() + std::time::Duration::from_secs(60);
        let state = loop {
            let state = run::state(&w.ops, &w.deny, back).await.unwrap();
            if matches!(state.run, RunState::Done { .. }) {
                break state;
            }
            assert!(stund::Instant::now() < within, "{state:?}");
            tokio::task::yield_now().await;
        };
        assert_eq!(state.takes_back, Some(id));
        assert_eq!(state.run, RunState::Done { done: 2, of: 2 });
        assert!(state.refused.is_empty(), "{state:?}");
        assert_eq!(w.get("a.txt").await.unwrap(), "A\n");
        assert_eq!(w.get("b.txt").await.unwrap(), "B\n");
        let turns = run::turns(&w.ops, "s1").await.unwrap().turns;
        assert!(matches!(turns[0].undo, TurnUndo::Can), "{turns:?}");
    });
}

impl World {
    /// Takes the running undo OPERATION back and waits for the end of its run; the refusals.
    async fn take_back_run(&self, operation: u64) -> Vec<NoUndo> {
        let answer = act::take_back(&self.ops, &self.deny, operation, &[])
            .await
            .unwrap();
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

    async fn rows(&self) -> ReviewFiles {
        let params = ReviewFilesParams {
            session: session(),
            all: Some(true),
        };
        show::files(&self.ops, &self.deny, &params).await.unwrap()
    }
}

#[test]
fn a_file_that_i_deleted_later_says_so_and_no_undo_brings_it_back() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "a\n").await;
        w.call("s1", 1, "a.txt", Some("agent\n")).await;
        w.remove("a.txt").await;
        let files = w.rows().await;
        assert_eq!(files.unreviewed, 0);
        let gone = NoUndo::DeletedLater {
            by: ReviewWriter::Outside,
        };
        let row = &files.files[0];
        assert_eq!((row.open, row.no_undo.clone()), (0, Some(gone.clone())));
        let card = w.card(UndoChoice::Session).await;
        assert_eq!(card[0].no_undo, Some(gone.clone()));
        assert_eq!(w.undo_item(item(&card[0]), Vec::new()).await.1, Some(gone));
        assert_eq!(w.get("a.txt").await, None);
    });
}

#[test]
fn a_later_change_on_other_lines_is_named_by_its_line_and_stays() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "1\n2\n3\n4\n5\n").await;
        w.call("s1", 1, "a.txt", Some("one\n2\n3\n4\n5\n")).await;
        w.save("a.txt", "one\n2\n3\n4\nfive\n").await;
        let card = w.card(UndoChoice::Session).await;
        let mine = LaterChange {
            line: 5,
            by: ReviewWriter::You,
        };
        assert_eq!(card[0].later, Some(mine));
        assert!(!card[0].marks.mixed);
    });
}

#[test]
fn a_change_that_no_step_names_is_counted_and_not_named() {
    run_on(async {
        let mut w = World::new().await;
        w.put("a.txt", "a\n").await;
        w.put("before.txt", "x\n").await;
        w.call("s1", 1, "a.txt", Some("A\n")).await;
        assert_eq!(w.rows().await.unnamed, 0);
        w.put("between.txt", "no step\n").await;
        w.call("s1", 1, "a.txt", Some("AA\n")).await;
        w.put("after.txt", "no step\n").await;
        let files = w.rows().await;
        assert_eq!(files.unnamed, 2);
        assert_eq!(files.files.len(), 1);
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
