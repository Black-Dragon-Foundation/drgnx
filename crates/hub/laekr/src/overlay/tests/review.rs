//! A call is made whole or not at all, and two agents in one file lose nothing without a word.

use super::*;
use proptest::prelude::*;

const ONE: &str = "ext:claude:1-ab";
const TWO: &str = "ext:claude:2-cd";

async fn check_all(svc: &Service, s: &Seat) -> Verdict {
    svc.overlay_check(
        s,
        set().await,
        Commands::default(),
        Default::default(),
        None,
    )
    .await
    .unwrap()
}

/// A call with a change that goes in and a change that is refused writes nothing, also when it is sent again: an
/// insertion does not go in twice.
#[test]
fn a_call_with_a_refused_change_writes_nothing() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        disk(&root, "a.rs", A).await;
        let s = seat(&svc, &root, ONE).await;
        let insert = Change {
            at: Target::Insert {
                path: "a.rs".to_owned(),
                after: 1,
            },
            new: "added\n".to_owned(),
        };
        let stale = Change {
            at: Target::Handle(Handle::of("a.rs", None, "no such line\n", 3, 3)),
            new: "x\n".to_owned(),
        };
        for _ in 0..2 {
            let out = svc
                .overlay_edit(&s, vec![insert.clone(), stale.clone()])
                .await
                .unwrap();
            assert!(matches!(out[1], Outcome::Refused { .. }), "{out:?}");
            assert_eq!(svc.overlay_files(&s).await.unwrap(), []);
        }
    });
}

#[test]
fn a_check_names_its_files_and_an_empty_overlay_has_no_token() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        disk(&root, "a.rs", A).await;
        let s = seat(&svc, &root, ONE).await;
        let empty = check_all(&svc, &s).await.text();
        assert!(!empty.contains("token:"), "{empty}");
        svc.overlay_edit(&s, vec![line("a.rs", 1, "ONE\n")])
            .await
            .unwrap();
        let text = check_all(&svc, &s).await.text();
        assert!(text.contains("files: a.rs\n"), "{text}");
    });
}

/// Each call reads a file of the disk once: the text that an op planned over is the text that it changes.
#[test]
fn a_call_reads_a_file_of_the_disk_once() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().to_owned();
    saman::entry(|b| {
        eitri::fs::write(b, root.join("a.rs"), "first\n").unwrap();
        let texts = BTreeMap::new();
        let view = DiskView {
            b,
            root: &root,
            texts: &texts,
            read: Default::default(),
        };
        assert_eq!(view.text("a.rs").unwrap().as_deref(), Some("first\n"));
        eitri::fs::write(b, root.join("a.rs"), "second\n").unwrap();
        assert_eq!(view.text("a.rs").unwrap().as_deref(), Some("first\n"));
    })
    .unwrap();
}

/// The list changed after the first question: the door that is asked before the write refuses, nothing is written, the
/// overlay is kept, and the refusal names the file.
#[test]
fn the_door_is_asked_again_before_the_write() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        disk(&root, "a.rs", A).await;
        let s = seat(&svc, &root, ONE).await;
        svc.overlay_edit(&s, vec![line("a.rs", 1, "ONE\n")])
            .await
            .unwrap();
        let token = check_all(&svc, &s).await.token;
        let mut asked = Vec::new();
        let refused = svc
            .overlay_commit(
                &s,
                token.clone(),
                None,
                answered(Default::default()),
                |files| {
                    asked = files;
                    std::future::ready(Err("a.rs: on the deny list".to_owned()))
                },
            )
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(asked, ["a.rs"]);
        assert!(refused.to_string().contains("a.rs"), "{refused}");
        assert_eq!(on_disk(&root, "a.rs").await.as_deref(), Some(A));
        assert_eq!(held(&svc, &s).await, ["a.rs"]);
        // the overlay is not left in a commit: the same token writes once the door lets it through
        svc.overlay_commit(&s, token, None, answered(Default::default()), allow)
            .await
            .unwrap()
            .unwrap();
    });
}

/// An added file never goes over a file that is there: one of the overlay or one of the disk, by patch or by edit.
#[test]
fn an_added_file_does_not_go_over_one_that_is_there() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        disk(&root, "a.rs", A).await;
        disk(&root, "b.rs", A).await;
        let s = seat(&svc, &root, ONE).await;
        svc.overlay_edit(&s, vec![line("a.rs", 1, "ONE\n")])
            .await
            .unwrap();
        for path in ["a.rs", "b.rs"] {
            let patch = format!("*** Begin Patch\n*** Add File: {path}\n+new\n*** End Patch\n");
            let patch = hefill::apply::Patch::read(&patch).unwrap();
            let (out, _) = svc.overlay_patch(&s, patch).await.unwrap();
            assert!(matches!(out[0], Outcome::Refused { .. }), "{path}: {out:?}");
            let add = Change {
                at: Target::NewFile { path: path.into() },
                new: "new\n".into(),
            };
            let out = svc.overlay_edit(&s, vec![add]).await.unwrap();
            assert!(matches!(out[0], Outcome::Refused { .. }), "{path}: {out:?}");
        }
        assert_eq!(held(&svc, &s).await, ["a.rs"]);
        let kept = svc.overlay_files(&s).await.unwrap().remove(0);
        assert_eq!(kept.after.as_deref(), Some("ONE\ntwo\nthree\nfour\nfive\n"));
    });
}

/// The stream of the overlay of S.
async fn stream_of(svc: &Service, s: &Seat) -> StreamId {
    let at = s.clone();
    svc.call(move |_, st| find(st, &at))
        .await
        .unwrap()
        .unwrap()
        .expect("the overlay")
}

/// A disk whose write panics.
struct Breaks;

impl commit::Files for Breaks {
    fn read(&self, b: &saman::Blocking, root: &Path, path: &str) -> villa::Result<Option<Vec<u8>>> {
        commit::Disk.read(b, root, path)
    }

    fn write(
        &self,
        _: &saman::Blocking,
        _: &Path,
        _: &str,
        _: Option<eitri::safe::Id>,
        _: Option<&[u8]>,
    ) -> villa::Result<Vec<std::path::PathBuf>> {
        panic!("the disk breaks")
    }
}

/// After a panic in the write the answer names the files that can be written, and the overlay is not left in a commit.
#[test]
fn a_write_that_panics_names_the_files_and_leaves_no_commit() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let mut svc = service(d.path()).await;
        svc.disk = Arc::new(Breaks);
        let root = d.path().join("w");
        let s = two_changed(&svc, &root).await;
        let token = check_all(&svc, &s).await.token;
        let refused = commit_of(&svc, &s, &token).await.unwrap_err();
        match &refused {
            Refusal::Unsure { files, .. } => assert_eq!(files, &["a.rs", "b.rs"]),
            other => panic!("{other:?}"),
        }
        // the check's token stands, as after every commit that did not write
        assert_eq!(svc.overlay_state(&s).await.unwrap().word(), "checked");
    });
}

/// The files are written and the store refuses the end of the commit: the answer says that they are written.
#[test]
fn a_store_that_does_not_take_the_end_names_the_written_files() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        let s = two_changed(&svc, &root).await;
        let token = check_all(&svc, &s).await.token;
        let db = d.path().join("streams").join("streams.db");
        let refused = svc
            .overlay_commit(&s, token, None, answered(Default::default()), |_| async {
                // from here the store does not take the end of an overlay
                crate::clock::blocking(move |_| {
                    urdr::open_fixture(&db)
                        .unwrap()
                        .execute_batch(
                            "create trigger no_end before update on overlay when new.state = 'ended' \
                             begin select raise(abort, 'no end'); end;",
                        )
                        .unwrap();
                })
                .await
                .unwrap();
                Ok(())
            })
            .await
            .unwrap()
            .unwrap_err();
        match &refused {
            Refusal::NotRecorded { files, .. } => assert_eq!(files, &["a.rs", "b.rs"]),
            other => panic!("{other:?}"),
        }
        assert_eq!(on_disk(&root, "a.rs").await.as_deref(), Some(CHANGED));
    });
}

/// A commit whose call is dropped leaves the state in a commit that no one runs: the next call ends it, and not before.
#[test]
fn a_dropped_commit_is_ended_by_the_next_call() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        let s = two_changed(&svc, &root).await;
        let token = check_all(&svc, &s).await.token;
        let (at_door, reached) = tokio::sync::oneshot::channel::<()>();
        let commit = svc.overlay_commit(&s, token, None, answered(Default::default()), |_| async {
            svc.overlay_settle(&s).await.unwrap();
            assert_eq!(svc.overlay_state(&s).await.unwrap().word(), "committing");
            at_door.send(()).unwrap();
            std::future::pending::<Result<(), String>>().await
        });
        tokio::select! {
            _ = commit => panic!("the door has not answered"),
            r = reached => r.unwrap(),
        }
        assert_eq!(svc.overlay_state(&s).await.unwrap().word(), "committing");
        svc.overlay_settle(&s).await.unwrap();
        assert_eq!(svc.overlay_state(&s).await.unwrap().word(), "open");
    });
}

/// One key that two agents use: their handles are of what each read, which can be old.
#[derive(Clone, Debug)]
enum Shared {
    Read(usize),
    Edit(usize, prop::sample::Index),
}

fn shared() -> impl Strategy<Value = Shared> {
    prop_oneof![
        (0..2usize).prop_map(Shared::Read),
        (0..2usize, any::<prop::sample::Index>()).prop_map(|(a, i)| Shared::Edit(a, i)),
    ]
}

/// Runs STEPS: an edit by an old handle is refused, or it adds its line after a line with the text that was shown; no
/// added line is ever lost.
async fn shared_overlay(steps: Vec<Shared>) {
    let d = tempfile::tempdir().unwrap();
    let svc = service(d.path()).await;
    let root = d.path().join("w");
    let start = "    }\n\n    }\n\n    }\n";
    disk(&root, "a.rs", start).await;
    let s = seat(&svc, &root, ONE).await;
    let mut seen = [start.to_owned(), start.to_owned()];
    for (n, step) in steps.iter().enumerate() {
        match step {
            Shared::Read(a) => seen[*a] = view_of(&svc, &s).await,
            Shared::Edit(a, at) => {
                let shown: Vec<&str> = seen[*a].split_inclusive('\n').collect();
                let at = at.index(shown.len()) as u32 + 1;
                let target = hefill::read::Target {
                    path: "a.rs".to_owned(),
                    symbol: None,
                    start: at,
                    end: at,
                };
                let was = shown[at as usize - 1];
                let marker = format!("added {n}\n");
                let change = Change {
                    at: Target::Handle(hefill::read::handle_of(&target, &seen[*a])),
                    new: format!("{was}{marker}"),
                };
                let before = view_of(&svc, &s).await;
                let out = svc.overlay_edit(&s, vec![change]).await.unwrap();
                let after = view_of(&svc, &s).await;
                if matches!(out[0], Outcome::In { .. }) {
                    let mut lines: Vec<&str> = after.split_inclusive('\n').collect();
                    let put = lines.iter().position(|l| *l == marker).unwrap();
                    assert_eq!(lines[put - 1], was, "{n}: {after:?}");
                    lines.remove(put);
                    assert_eq!(lines.concat(), before, "{n}: something else changed");
                } else {
                    assert_eq!(after, before, "{n}");
                }
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]
    #[test]
    fn two_agents_of_one_key_with_old_handles_lose_no_line(steps in prop::collection::vec(shared(), 1..14)) {
        run(shared_overlay(steps));
    }
}

/// What one of two agents, or the user, does next.
#[derive(Clone, Debug)]
enum Step {
    /// The agent adds its own line after a line of its view.
    Edit(usize, prop::sample::Index),
    /// The user saves the file with one more line.
    Save(prop::sample::Index, u8),
    Commit(usize),
    Rebase(usize),
    Discard(usize),
}

fn step() -> impl Strategy<Value = Step> {
    let agent = 0..2usize;
    prop_oneof![
        3 => (agent.clone(), any::<prop::sample::Index>()).prop_map(|(a, i)| Step::Edit(a, i)),
        2 => (any::<prop::sample::Index>(), 0..2u8).prop_map(|(i, l)| Step::Save(i, l)),
        2 => agent.clone().prop_map(Step::Commit),
        1 => agent.clone().prop_map(Step::Rebase),
        1 => agent.prop_map(Step::Discard),
    ]
}

/// Many equal lines.
const EQUAL: [&str; 2] = ["    }\n", "\n"];

/// The text of a.rs as the agent of S sees it.
async fn view_of(svc: &Service, s: &Seat) -> String {
    match svc.overlay_files(s).await.unwrap().pop() {
        Some(c) => c.after.unwrap_or_default(),
        None => on_disk(&s.root, "a.rs").await.unwrap(),
    }
}

/// Runs STEPS and holds after each: a line that an agent added is in its overlay until the agent commits or discards
/// it, and a line that reached the disk stays there.
async fn never_lost(steps: Vec<Step>) {
    let d = tempfile::tempdir().unwrap();
    let svc = service(d.path()).await;
    let root = d.path().join("w");
    disk(&root, "a.rs", "    }\n\n    }\n\n    }\n").await;
    let seats = [seat(&svc, &root, ONE).await, seat(&svc, &root, TWO).await];
    let mut held: [Vec<String>; 2] = Default::default();
    let mut saved: Vec<String> = Vec::new();
    for (n, step) in steps.iter().enumerate() {
        match step {
            Step::Edit(a, at) => {
                let view = view_of(&svc, &seats[*a]).await;
                let lines = view.split_inclusive('\n').count() as u32;
                let at = at.index(lines as usize) as u32 + 1;
                let target = hefill::read::Target {
                    path: "a.rs".to_owned(),
                    symbol: None,
                    start: at,
                    end: at,
                };
                let marker = format!("added {n}\n");
                let was: String = view
                    .split_inclusive('\n')
                    .nth(at as usize - 1)
                    .unwrap()
                    .to_owned();
                let change = Change {
                    at: Target::Handle(hefill::read::handle_of(&target, &view)),
                    new: format!("{was}{marker}"),
                };
                let out = svc.overlay_edit(&seats[*a], vec![change]).await.unwrap();
                // the handle is of the agent's own view as it is now, so it goes in, at the line that was shown
                assert!(
                    matches!(out[0], Outcome::In { .. }),
                    "{n}: {out:?}\n{view:?}"
                );
                let mut want: Vec<&str> = view.split_inclusive('\n').collect();
                want.insert(at as usize, &marker);
                assert_eq!(view_of(&svc, &seats[*a]).await, want.concat(), "{n}");
                held[*a].push(marker);
            }
            Step::Save(at, line) => {
                let now = on_disk(&root, "a.rs").await.unwrap();
                let mut lines: Vec<&str> = now.split_inclusive('\n').collect();
                lines.insert(at.index(lines.len() + 1), EQUAL[*line as usize]);
                disk(&root, "a.rs", &lines.concat()).await;
            }
            Step::Commit(a) => {
                // a file that the disk changed is refused by the check until a rebase has merged it
                let checked = svc
                    .overlay_check(
                        &seats[*a],
                        set().await,
                        Commands::default(),
                        Default::default(),
                        None,
                    )
                    .await;
                if let Ok(v) = checked
                    && svc
                        .overlay_commit(
                            &seats[*a],
                            v.token,
                            None,
                            answered(Default::default()),
                            allow,
                        )
                        .await
                        .unwrap()
                        .is_ok()
                {
                    saved.append(&mut held[*a]);
                }
            }
            Step::Rebase(a) => {
                svc.overlay_rebase(&seats[*a]).await.unwrap();
            }
            Step::Discard(a) => {
                svc.overlay_discard(&seats[*a], None).await.unwrap();
                held[*a].clear();
            }
        }
        let now = on_disk(&root, "a.rs").await.unwrap();
        for marker in &saved {
            assert!(
                now.contains(marker),
                "{n} {step:?}: {marker:?} left the disk: {now:?}"
            );
        }
        for a in 0..2 {
            let view = view_of(&svc, &seats[a]).await;
            for marker in &held[a] {
                assert!(
                    view.contains(marker),
                    "{n} {step:?}: agent {a} lost {marker:?}: {view:?}"
                );
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]
    #[test]
    fn two_agents_in_one_file_lose_nothing_without_a_word(steps in prop::collection::vec(step(), 1..14)) {
        run(never_lost(steps));
    }
}

// --- invariant A: text that was told `in` leaves the overlay only when it is on the disk, or by a discard ---

/// The text of PATH as a read of the overlay shows it, else the disk's.
async fn read_of(svc: &Service, s: &Seat, path: &str) -> String {
    let held = svc.overlay_files(s).await.unwrap();
    match held.into_iter().find(|c| c.path == path) {
        Some(c) => c.after.unwrap_or_default(),
        None => on_disk(&s.root, path).await.unwrap_or_default(),
    }
}

async fn check_of(svc: &Service, s: &Seat, only: &[&str]) -> String {
    let only = only.iter().map(|p| (*p).to_owned()).collect();
    svc.overlay_check(
        s,
        set().await,
        Commands::default(),
        Default::default(),
        Some(only),
    )
    .await
    .unwrap()
    .token
}

/// A settle and an edit that wait in the store's queue directly behind the start of a commit: the commit is held from the
/// same step that starts it, so the settle ends nothing and the edit is refused.
#[test]
fn a_settle_behind_the_start_of_a_commit_ends_nothing() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        let s = two_changed(&svc, &root).await;
        let token = check_of(&svc, &s, &["a.rs"]).await;
        let (edited, wait) = tokio::sync::oneshot::channel::<()>();
        let commit = svc.overlay_commit(&s, token, None, answered(Default::default()), |_| async {
            wait.await.unwrap();
            Ok(())
        });
        // the store takes the commit's start, the settle and this job one after the other, while this thread waits, so
        // that the commit's own task does not run between them
        let (ran, wait_ran) = std::sync::mpsc::channel::<()>();
        let marker = svc.call(move |_, _| ran.send(()).unwrap());
        let hold = async { saman::recv_held(&wait_ran) };
        let settle = svc.overlay_settle(&s);
        let other = async {
            let (settled, marked, waited) = tokio::join!(settle, marker, hold);
            settled.unwrap();
            marked.unwrap();
            waited.unwrap();
            let late = svc.overlay_edit(&s, vec![line("a.rs", 2, "LATE\n")]).await;
            edited.send(()).unwrap();
            late
        };
        let (done, late) = tokio::join!(commit, other);
        if late.is_ok() {
            assert!(read_of(&svc, &s, "a.rs").await.contains("LATE"), "lost");
        }
        assert!(late.is_err(), "{late:?}");
        done.unwrap().unwrap();
    });
}

/// A file whose overlay text is another one than the commit wrote stays in the overlay, however the text changed: here
/// the commit is ended under its feet and an edit goes in before it writes.
#[test]
fn a_file_that_changed_during_its_commit_stays_in_the_overlay() {
    for only in [&["a.rs"][..], &["a.rs", "b.rs"][..]] {
        let d = tempfile::tempdir().unwrap();
        run(async {
            let svc = service(d.path()).await;
            let root = d.path().join("w");
            let s = two_changed(&svc, &root).await;
            let token = check_of(&svc, &s, only).await;
            let stream = stream_of(&svc, &s).await;
            let done = svc
                .overlay_commit(&s, token, None, answered(Default::default()), |_| async {
                    svc.call(move |_, st| st.overlay_event(stream, &OverlayEvent::Restart))
                        .await
                        .unwrap()
                        .unwrap();
                    let out = svc.overlay_edit(&s, vec![line("a.rs", 2, "LATE\n")]).await;
                    assert!(matches!(out.unwrap()[0], Outcome::In { .. }));
                    Ok(())
                })
                .await
                .unwrap();
            assert!(done.is_ok(), "{only:?}: {done:?}");
            assert!(read_of(&svc, &s, "a.rs").await.contains("LATE"), "{only:?}");
            assert!(
                held(&svc, &s).await.contains(&"a.rs".to_owned()),
                "{only:?}"
            );
            // what was written is the base of the file that stays: a check and a commit of it go on
            let token = check_of(&svc, &s, &["a.rs"]).await;
            commit_of(&svc, &s, &token).await.unwrap();
            let on = on_disk(&root, "a.rs").await.unwrap();
            assert!(on.contains("LATE"), "{only:?}: {on}");
        });
    }
}

/// A disk that does not take the next write of one file.
struct FailsOn(Arc<std::sync::Mutex<Option<String>>>);

impl commit::Files for FailsOn {
    fn read(&self, b: &saman::Blocking, root: &Path, path: &str) -> villa::Result<Option<Vec<u8>>> {
        commit::Disk.read(b, root, path)
    }

    fn write(
        &self,
        b: &saman::Blocking,
        root: &Path,
        path: &str,
        expected: Option<eitri::safe::Id>,
        bytes: Option<&[u8]>,
    ) -> villa::Result<Vec<std::path::PathBuf>> {
        if saman::lock(&self.0).take_if(|f| f == path).is_some() {
            return Err(villa::Error::invalid("the disk does not take it"));
        }
        commit::Disk.write(b, root, path, expected, bytes)
    }
}

/// The files that a failed commit wrote are on the disk, so they leave the overlay: what the user does with one of them
/// after that is not written over by the next commit.
#[test]
fn a_file_that_a_failed_commit_wrote_leaves_the_overlay() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let mut svc = service(d.path()).await;
        svc.disk = Arc::new(FailsOn(Arc::new(std::sync::Mutex::new(Some(
            "b.rs".to_owned(),
        )))));
        let root = d.path().join("w");
        let s = two_changed(&svc, &root).await;
        let token = check_all(&svc, &s).await.token;
        let refused = commit_of(&svc, &s, &token).await.unwrap_err();
        assert!(
            matches!(&refused, Refusal::NotWritten { written, .. } if written == &["a.rs"]),
            "{refused:?}"
        );
        assert_eq!(held(&svc, &s).await, ["b.rs"]);
        disk(&root, "a.rs", A).await;
        let token = check_all(&svc, &s).await.token;
        commit_of(&svc, &s, &token).await.unwrap();
        assert_eq!(on_disk(&root, "a.rs").await.as_deref(), Some(A));
    });
}

/// What two agents of one key do to one overlay, while a commit runs too; and what happens around them.
#[derive(Clone, Debug)]
enum Act {
    Edit(usize),
    Check(usize),
    Settle,
    Discard(Option<usize>),
    /// A running commit ended under its feet, as a settle that does not see it would.
    Cut,
    /// The user saves a file with one more line, at its start or at its end.
    Save(usize, bool),
    /// The next write of the file fails.
    FailWrite(usize),
    Rebase,
}

fn one_act() -> impl Strategy<Value = Act> {
    prop_oneof![
        4 => (0..2usize).prop_map(Act::Edit),
        3 => (0..3usize).prop_map(Act::Check),
        2 => Just(Act::Settle),
        1 => prop::option::of(0..2usize).prop_map(Act::Discard),
        1 => Just(Act::Cut),
        2 => (0..2usize, any::<bool>()).prop_map(|(f, top)| Act::Save(f, top)),
        1 => (0..2usize).prop_map(Act::FailWrite),
        2 => Just(Act::Rebase),
    ]
}

const FILES: [&str; 2] = ["a.rs", "b.rs"];

/// How a commit of a run ends for the one who asked for it.
#[derive(Clone, Copy, Debug)]
enum End {
    Answered,
    /// The call is dropped while the door has not answered.
    Dropped,
    /// The hub starts again after the commit.
    Restart,
}

struct Told {
    /// The lines that were told `in` and not discarded, with their files.
    lines: Vec<(&'static str, String)>,
    /// The lines that the user saved, with their files.
    saved: Vec<(&'static str, String)>,
    token: Option<String>,
    next: usize,
    fail: Arc<std::sync::Mutex<Option<String>>>,
}

async fn take(svc: &Service, s: &Seat, step: &Act, told: &std::sync::Mutex<Told>) {
    match step {
        Act::Edit(f) => {
            let path = FILES[*f];
            let n = read_of(svc, s, path).await.lines().count() as u32;
            let new = {
                let mut t = saman::lock(told);
                t.next += 1;
                format!("w{}w\n", t.next)
            };
            let change = Change {
                at: Target::Insert {
                    path: path.to_owned(),
                    after: n,
                },
                new: new.clone(),
            };
            if let Ok(out) = svc.overlay_edit(s, vec![change]).await
                && matches!(out[0], Outcome::In { .. })
            {
                saman::lock(told).lines.push((path, new));
            }
        }
        Act::Check(which) => {
            let only = match which {
                0 => vec!["a.rs".to_owned()],
                1 => vec!["b.rs".to_owned()],
                _ => vec!["a.rs".to_owned(), "b.rs".to_owned()],
            };
            let verdict = svc
                .overlay_check(
                    s,
                    set().await,
                    Commands::default(),
                    Default::default(),
                    Some(only),
                )
                .await;
            if let Ok(v) = verdict {
                saman::lock(told).token = Some(v.token);
            }
        }
        Act::Settle => svc.overlay_settle(s).await.unwrap(),
        Act::Cut => {
            let at = s.clone();
            svc.call(move |_, st| -> villa::Result<()> {
                if let Some(x) = find(st, &at)?
                    && matches!(st.overlay_state(x)?, OverlayState::Committing { .. })
                {
                    st.overlay_event(x, &OverlayEvent::Restart)?;
                }
                Ok(())
            })
            .await
            .unwrap()
            .unwrap();
        }
        Act::Discard(which) => {
            let only = which.map(|f| vec![FILES[f].to_owned()]);
            if svc.overlay_discard(s, only).await.is_ok() {
                saman::lock(told)
                    .lines
                    .retain(|(p, _)| which.is_some_and(|f| FILES[f] != *p));
            }
        }
        Act::Save(f, top) => {
            let path = FILES[*f];
            let new = {
                let mut t = saman::lock(told);
                t.next += 1;
                format!("u{}u\n", t.next)
            };
            let was = on_disk(&s.root, path).await.unwrap_or_default();
            let now = if *top {
                format!("{new}{was}")
            } else {
                format!("{was}{new}")
            };
            disk(&s.root, path, &now).await;
            saman::lock(told).saved.push((path, new));
        }
        Act::FailWrite(f) => {
            let fail = saman::lock(told).fail.clone();
            *saman::lock(&fail) = Some(FILES[*f].to_owned());
        }
        Act::Rebase => {
            // refused while a commit runs
            svc.overlay_rebase(s).await.map(drop).unwrap_or_default();
        }
    }
}

/// The service of DIR with a disk that FAIL makes fail.
async fn failing(dir: &Path, fail: &Arc<std::sync::Mutex<Option<String>>>) -> Service {
    let mut svc = service(dir).await;
    svc.disk = Arc::new(FailsOn(fail.clone()));
    svc
}

/// COMMIT dropped when STEPS are done. A commit that was refused at its start ends by itself: the steps go on to their end
/// then, because a discard whose answer nobody hears is made all the same, and the list of the told lines would keep them.
async fn dropped_after(commit: impl Future<Output = ()>, steps: impl Future<Output = ()>) {
    let mut steps = std::pin::pin!(steps);
    tokio::select! {
        biased;
        () = commit => steps.await,
        () = &mut steps => {}
    }
}

/// Polls FUT once: whether it still waits.
async fn waits<F: Future>(mut fut: std::pin::Pin<&mut F>) -> bool {
    std::future::poll_fn(|cx| std::task::Poll::Ready(fut.as_mut().poll(cx).is_pending())).await
}

/// The state of SEAT's overlay as the events in the store give it.
async fn state_of(svc: &Service, s: &Seat) -> Option<OverlayState> {
    let at = s.clone();
    svc.call(move |_, st| find(st, &at).unwrap().map(|x| st.overlay_state(x).unwrap()))
        .await
        .unwrap()
}

/// [D] (2026-12-29: `no_order_of_commit_settle_edit_and_discard_loses_a_told_line` said once that a line was lost) The
/// commit ends by itself after the store made a discard and before the one who asked for it heard the answer: the discarded
/// line is not a told line any more. The order is forced: the caller of the discard hears only after the commit has ended,
/// and the commit's token is stale only when the discard was made before it began.
#[test]
fn a_discard_that_a_refused_commit_overtakes_is_in_the_list() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let fail = Arc::new(std::sync::Mutex::new(None));
        let svc = failing(d.path(), &fail).await;
        let root = d.path().join("w");
        for path in FILES {
            disk(&root, path, A).await;
        }
        let s = seat(&svc, &root, ONE).await;
        let told = std::sync::Mutex::new(Told {
            lines: Vec::new(),
            saved: Vec::new(),
            token: None,
            next: 0,
            fail,
        });
        take(&svc, &s, &Act::Edit(0), &told).await;
        take(&svc, &s, &Act::Check(2), &told).await;
        assert_eq!(saman::lock(&told).lines.len(), 1);
        let token = saman::lock(&told).token.clone().expect("a check");
        let (ended, end) = tokio::sync::oneshot::channel::<()>();
        let commit = async {
            // the steps are asked once first: their discard is in the store's queue before this commit's start
            tokio::task::yield_now().await;
            let done = svc
                .overlay_commit(&s, token, None, answered(Default::default()), |_| async {
                    Ok(())
                })
                .await
                .unwrap();
            assert!(matches!(done, Err(Refusal::StaleToken)), "{done:?}");
            ended.send(()).unwrap_or_default();
        };
        let steps = async {
            let gone = svc.overlay_discard(&s, None).await;
            // the answer is heard only after the commit has ended
            end.await.unwrap_or_default();
            assert!(gone.is_ok(), "{gone:?}");
            saman::lock(&told).lines.clear();
        };
        dropped_after(commit, steps).await;
        assert!(!read_of(&svc, &s, "a.rs").await.contains("w1w"));
        assert!(saman::lock(&told).lines.is_empty(), "the discard was made");
    });
}

/// A caller of a commit and a caller of a discard are dropped in the middle of their calls: the text and the events agree,
/// and no line is lost. The commit is dropped while its door has not answered; the discard while the store's thread is held,
/// so its job waits in the queue.
#[test]
fn a_dropped_commit_and_a_dropped_discard_lose_no_line() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let fail = Arc::new(std::sync::Mutex::new(None));
        let mut svc = failing(d.path(), &fail).await;
        let root = d.path().join("w");
        for path in FILES {
            disk(&root, path, A).await;
        }
        let s = seat(&svc, &root, ONE).await;
        let told = std::sync::Mutex::new(Told {
            lines: Vec::new(),
            saved: Vec::new(),
            token: None,
            next: 0,
            fail: fail.clone(),
        });
        take(&svc, &s, &Act::Edit(0), &told).await;
        take(&svc, &s, &Act::Check(2), &told).await;
        let token = saman::lock(&told).token.clone().expect("a check");
        {
            let (asked, at_door) = tokio::sync::oneshot::channel::<()>();
            let commit =
                svc.overlay_commit(&s, token, None, answered(Default::default()), |_| async {
                    asked.send(()).unwrap_or_default();
                    std::future::pending::<Result<(), String>>().await
                });
            tokio::select! {
                biased;
                done = commit => panic!("the commit ended: {done:?}"),
                door = at_door => door.unwrap(),
            }
        }
        // the caller was dropped after the start of the commit and before any write
        let state = state_of(&svc, &s).await;
        assert!(
            matches!(state, Some(OverlayState::Committing { .. })),
            "{state:?}"
        );
        assert_eq!(on_disk(&root, "a.rs").await.as_deref(), Some(A));
        svc.overlay_settle(&s).await.unwrap();
        assert!(
            read_of(&svc, &s, "a.rs").await.contains("w1w"),
            "a line is lost"
        );
        {
            let (open, gate) = std::sync::mpsc::channel::<()>();
            let mut held = std::pin::pin!(svc.call(move |b, _| saman::recv(b, &gate)));
            assert!(waits(held.as_mut()).await);
            {
                let discard = std::pin::pin!(svc.overlay_discard(&s, None));
                assert!(
                    waits(discard).await,
                    "the discard ended before its caller was dropped"
                );
            }
            open.send(()).unwrap();
            held.await.unwrap().unwrap();
        }
        // the discard is made all the same: the events say so, and the text is the disk's, also after a restart
        for restarted in [false, true] {
            if restarted {
                crate::clock::blocking(move |b| {
                    svc.stop(b);
                    drop(svc);
                })
                .await
                .unwrap();
                svc = failing(d.path(), &fail).await;
                svc.open_project(&root, "main").await.unwrap();
            }
            let state = state_of(&svc, &s).await;
            assert!(
                matches!(state, None | Some(OverlayState::Ended { .. })),
                "{state:?}"
            );
            assert_eq!(read_of(&svc, &s, "a.rs").await, A);
            assert_eq!(on_disk(&root, "a.rs").await.as_deref(), Some(A));
        }
    });
}

/// Invariant A over orders of commit, settle, edit and discard, with saves of the user, failed writes, rebases, dropped
/// calls and restarts: no told line leaves both the disk and the overlay, and no saved line leaves the disk.
async fn told_lines_stay(runs: Vec<(Vec<Act>, Vec<Act>, End)>) {
    let d = tempfile::tempdir().unwrap();
    let fail = Arc::new(std::sync::Mutex::new(None));
    let mut svc = failing(d.path(), &fail).await;
    let root = d.path().join("w");
    for path in FILES {
        disk(&root, path, A).await;
    }
    let s = seat(&svc, &root, ONE).await;
    let told = std::sync::Mutex::new(Told {
        lines: Vec::new(),
        saved: Vec::new(),
        token: None,
        next: 0,
        fail: fail.clone(),
    });
    for (before, during, end) in runs {
        for step in &before {
            take(&svc, &s, step, &told).await;
        }
        let token = saman::lock(&told).token.clone();
        if let Some(token) = token {
            let (ran, wait) = tokio::sync::oneshot::channel::<()>();
            let commit =
                svc.overlay_commit(&s, token, None, answered(Default::default()), |_| async {
                    wait.await.unwrap();
                    Ok(())
                });
            let steps = async {
                for step in &during {
                    take(&svc, &s, step, &told).await;
                }
            };
            if matches!(end, End::Dropped) {
                dropped_after(async { drop(commit.await.unwrap()) }, steps).await;
            } else {
                let steps = async {
                    steps.await;
                    // a commit that was refused at its start has no door to wait at
                    ran.send(()).unwrap_or_default();
                };
                let (done, ()) = tokio::join!(commit, steps);
                drop(done.unwrap());
            }
        }
        if matches!(end, End::Restart) {
            crate::clock::blocking(move |b| {
                svc.stop(b);
                drop(svc);
            })
            .await
            .unwrap();
            svc = failing(d.path(), &fail).await;
            svc.open_project(&root, "main").await.unwrap();
        }
        let (lines, saved) = {
            let t = saman::lock(&told);
            (t.lines.clone(), t.saved.clone())
        };
        for (path, new) in lines {
            let disk = on_disk(&root, path).await.unwrap_or_default();
            assert!(
                disk.contains(&new) || read_of(&svc, &s, path).await.contains(&new),
                "{path}: {new:?} is lost"
            );
        }
        for (path, new) in saved {
            let disk = on_disk(&root, path).await.unwrap_or_default();
            assert!(
                disk.contains(&new),
                "{path}: the user's {new:?} is written over"
            );
        }
    }
}

fn one_end() -> impl Strategy<Value = End> {
    prop_oneof![
        3 => Just(End::Answered),
        1 => Just(End::Dropped),
        1 => Just(End::Restart),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, ..ProptestConfig::default() })]

    #[test]
    fn no_order_of_commit_settle_edit_and_discard_loses_a_told_line(
        runs in prop::collection::vec(
            (
                prop::collection::vec(one_act(), 0..5),
                prop::collection::vec(one_act(), 0..4),
                one_end(),
            ),
            1..4,
        )
    ) {
        run(told_lines_stay(runs));
    }
}
