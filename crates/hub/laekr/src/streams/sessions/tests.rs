//! The sessions' port against a real store in a temporary folder: a session's writes, their causes, its one writer and the
//! refusal of an ended session's write.

use super::*;
use einherjar::history::StepClaim;
use skra::{Event, StreamId, TaskId, Version};
use spor::{Cause, WriterKind};
use std::path::PathBuf;

fn run<F: std::future::Future>(f: F) -> F::Output {
    saman::Executor::new(2).unwrap().block_on(f)
}

fn open_service(b: &saman::Blocking, dir: &Path) -> Arc<Service> {
    Arc::new(
        Service::open(
            b,
            &dir.join("streams"),
            straumr::Bus::new(straumr::Limits::default()),
        )
        .unwrap(),
    )
}

/// [`open_service`] from async code: one blocking hop (the store opens its files).
async fn service(dir: &Path) -> Arc<Service> {
    let dir = dir.to_owned();
    crate::clock::blocking(move |b| open_service(b, &dir))
        .await
        .unwrap()
}

fn alive() -> Ended {
    Arc::new(|_| false)
}

fn cause(step: &str) -> Cause {
    Cause {
        session: Some("a1".into()),
        step: Some(step.into()),
        task: Some("7".into()),
        decision: Some("decision:4".into()),
        ..Cause::default()
    }
}

async fn events_of(svc: &Service, s: StreamId) -> Vec<Event> {
    svc.call(move |b, st| st.events(b, s, None, &Version::default()))
        .await
        .unwrap()
        .unwrap()
}

/// The key of the test's one project on `main`.
async fn main_of(svc: &Service) -> spor::RepoBranch {
    svc.call(|_b, st| crate::streams::repo_branch_in(st, "main"))
        .await
        .unwrap()
}

async fn opened(svc: &Arc<Service>, root: &Path) {
    svc.open_project(root, "main").await.unwrap();
}

/// A session's write lands in the stream of its task, as the session's own writer, with the whole cause (session, step,
/// task, decision) on the batch's row, whether the hub records it as it lands (`on_agent_write`) or claims the
/// file the agent wrote (`claim`).
#[test]
fn an_agents_step_write_carries_its_cause_into_the_stream() {
    run(async {
        let d = tempfile::tempdir().unwrap();
        let root: PathBuf = d.path().join("work");
        eitri::fs::create_dir_all_async(&root).await.unwrap();
        let svc = service(d.path()).await;
        opened(&svc, &root).await;
        // the port blocks (the store's thread answers it): its calls go in one blocking hop
        let (s2, r2) = (svc.clone(), root.clone());
        crate::clock::blocking(move |b| {
            let tree = Sessions::new(s2, alive())
                .of_tree(b, &r2)
                .expect("a checkout the editor opened");
            let landed = Landing::landed();
            tree.on_agent_write(b, "a.txt", b"one\n", "a1", cause("3"), &landed)
                .unwrap();
            eitri::fs::write(b, r2.join("b.txt"), "two\n").unwrap();
            tree.claim(
                b,
                StepClaim {
                    named: &["b.txt".to_string()],
                    plain_git: false,
                    // what its edit tool said: without this or a tree the claim would be unsure
                    reports: &[einherjar::history::Report {
                        path: "b.txt".into(),
                        edits: vec![(None, "two\n".into())],
                        last: true,
                    }],
                    sid: "a1",
                    cause: cause("4"),
                    end: 11.0,
                    start: None,
                },
            )
            .unwrap();
        })
        .await
        .unwrap();
        let s = svc
            .stream_for(Some(TaskId(7)), &main_of(&svc).await)
            .await
            .unwrap();
        let takes = svc
            .call(move |b, st| st.takes(b, s))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(takes.len(), 2, "one take for each write: {takes:?}");
        assert_eq!(takes[0].cause, cause("3"));
        assert_eq!(takes[1].cause, cause("4"), "a claim keeps the task too");
        let text = svc
            .call(move |b, st| {
                (
                    st.text(b, s, Path::new("a.txt")),
                    st.text(b, s, Path::new("b.txt")),
                )
            })
            .await
            .unwrap();
        assert_eq!(text.0.unwrap().as_deref(), Some(b"one\n".as_slice()));
        assert_eq!(text.1.unwrap().as_deref(), Some(b"two\n".as_slice()));
        for e in events_of(&svc, s).await {
            assert_eq!(e.task, Some(TaskId(7)), "{e:?}");
        }
    })
}

/// A session is one writer: its resume (a new epoch, so a new port object over the same service) writes as the same
/// `WriterId`, and the registry holds one agent writer for it.
#[test]
fn a_session_keeps_one_writer_across_epochs() {
    run(async {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("work");
        eitri::fs::create_dir_all_async(&root).await.unwrap();
        let svc = service(d.path()).await;
        opened(&svc, &root).await;
        let (s2, r2) = (svc.clone(), root.clone());
        crate::clock::blocking(move |b| {
            for (epoch, text) in [(1, "one\n"), (2, "one\ntwo\n")] {
                let tree = Sessions::new(s2.clone(), alive())
                    .of_tree(b, &r2)
                    .expect("a checkout");
                let c = Cause {
                    session: Some("a1".into()),
                    step: Some(epoch.to_string()),
                    ..Cause::default()
                };
                tree.on_agent_write(b, "a.txt", text.as_bytes(), "a1", c, &Landing::landed())
                    .unwrap();
            }
        })
        .await
        .unwrap();
        let s = svc.stream_for(None, &main_of(&svc).await).await.unwrap();
        let evs = events_of(&svc, s).await;
        let writers: std::collections::BTreeSet<_> = evs.iter().map(|e| e.id.writer).collect();
        assert!(evs.len() >= 3, "{evs:?}");
        assert_eq!(writers.len(), 1, "one writer for the whole session");
        let who = *writers.iter().next().unwrap();
        let spec = svc
            .call(move |_b, st| st.writer_of(who))
            .await
            .unwrap()
            .unwrap();
        assert_eq!((spec.kind, spec.name.as_str()), (WriterKind::Agent, "a1"));
    })
}

/// A session whose `Life` is `Ended` writes nothing: the write and the claim are refused, and no event is added.
#[test]
fn an_ended_sessions_write_is_refused() {
    run(async {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("work");
        eitri::fs::create_dir_all_async(&root).await.unwrap();
        let svc = service(d.path()).await;
        opened(&svc, &root).await;
        let ended: Ended = Arc::new(|sid| sid == "a1");
        let port = {
            let (svc, root, ended) = (svc.clone(), root.clone(), ended.clone());
            move |b: &saman::Blocking| {
                Sessions::new(svc.clone(), ended.clone())
                    .of_tree(b, &root)
                    .expect("a checkout")
            }
        };
        let (p2, r2) = (port.clone(), root.clone());
        crate::clock::blocking(move |b| {
            let tree = p2(b);
            let landed = Landing::landed();
            let r = tree.on_agent_write(b, "a.txt", b"one\n", "a1", cause("1"), &landed);
            assert!(r.is_err(), "an ended session may not write");
            let e = r.unwrap_err();
            assert_eq!(e.kind(), villa::Kind::Refused, "{e}");
            eitri::fs::write(b, r2.join("b.txt"), "x\n").unwrap();
            let e = tree
                .claim(
                    b,
                    StepClaim {
                        named: &["b.txt".to_string()],
                        plain_git: false,
                        reports: &[],
                        sid: "a1",
                        cause: cause("2"),
                        end: 2.0,
                        start: None,
                    },
                )
                .unwrap_err();
            assert_eq!(e.kind(), villa::Kind::Refused, "{e}");
        })
        .await
        .unwrap();
        let s = svc.stream_for(None, &main_of(&svc).await).await.unwrap();
        assert!(events_of(&svc, s).await.is_empty(), "no event");
        // another session still writes
        crate::clock::blocking(move |b| {
            let landed = Landing::landed();
            port(b)
                .on_agent_write(b, "c.txt", b"y\n", "a2", Cause::default(), &landed)
                .unwrap()
        })
        .await
        .unwrap();
        assert!(!events_of(&svc, s).await.is_empty());
    })
}

/// The cause a step's claim gives: the step's, never a decision.
fn claimed(step: &str) -> Cause {
    Cause {
        decision: None,
        ..cause(step)
    }
}

/// The takes of task 7's stream and the text of `a.txt` in it.
async fn told(svc: &Service) -> (Vec<Cause>, String) {
    let s = svc
        .stream_for(Some(TaskId(7)), &main_of(svc).await)
        .await
        .unwrap();
    svc.call(move |b, st| {
        let takes = st.takes(b, s).unwrap();
        let text = st.text(b, s, Path::new("a.txt")).unwrap().unwrap();
        (
            takes.into_iter().map(|t| t.cause).collect(),
            String::from_utf8(text).unwrap(),
        )
    })
    .await
    .unwrap()
}

/// The claim of an earlier step that comes late, while a later write is under way, takes nothing back: the write's
/// record and its file are one step of the store, and a claim reads the disk in such a step. The order is forced: the
/// landing runs the late claim just before the file changes, wherever a claim could run there (anywhere but on the
/// store's own thread, which serves no claim meanwhile). The write's line keeps the write's reason.
#[test]
fn a_late_claim_never_comes_between_a_writes_record_and_its_file() {
    run(async {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("work");
        eitri::fs::create_dir_all_async(&root).await.unwrap();
        let svc = service(d.path()).await;
        opened(&svc, &root).await;
        let (s2, file) = (svc.clone(), root.join("a.txt"));
        crate::clock::blocking(move |b| {
            let tree = Sessions::new(s2.clone(), alive())
                .of_tree(b, &root)
                .expect("a checkout the editor opened");
            eitri::fs::write(b, &file, "one\n").unwrap();
            tree.on_agent_write(b, "a.txt", b"one\n", "a1", cause("3"), &Landing::landed())
                .unwrap();
            let store = s2.call_sync(b, |_, _| std::thread::current().id()).unwrap();
            let named = ["a.txt".to_string()];
            let landing = Landing::new({
                let (tree, named) = (tree.clone(), named.clone());
                move |b| {
                    if std::thread::current().id() != store {
                        tree.claim(
                            b,
                            StepClaim {
                                named: &named,
                                plain_git: false,
                                reports: &[],
                                sid: "a1",
                                cause: claimed("5"),
                                end: 11.0,
                                start: None,
                            },
                        )?;
                    }
                    Ok(eitri::fs::write(b, &file, "one\ntwo\n")?)
                }
            });
            tree.on_agent_write(b, "a.txt", b"one\ntwo\n", "a1", cause("7"), &landing)
                .unwrap();
            landing.end(b).unwrap();
            // the late claim behind the write, then the claim of the write's own step
            for step in ["5", "7"] {
                tree.claim(
                    b,
                    StepClaim {
                        named: &named,
                        plain_git: false,
                        reports: &[],
                        sid: "a1",
                        cause: claimed(step),
                        end: 12.0,
                        start: None,
                    },
                )
                .unwrap();
            }
        })
        .await
        .unwrap();
        let (causes, text) = told(&svc).await;
        assert_eq!(text, "one\ntwo\n");
        assert_eq!(causes, [cause("3"), cause("7")], "a claim found nothing");
    })
}

/// A write that does not land has no record: the stream says what is on the disk.
#[test]
fn a_write_that_does_not_land_is_not_recorded() {
    run(async {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("work");
        eitri::fs::create_dir_all_async(&root).await.unwrap();
        let svc = service(d.path()).await;
        opened(&svc, &root).await;
        let s2 = svc.clone();
        crate::clock::blocking(move |b| {
            let tree = Sessions::new(s2, alive())
                .of_tree(b, &root)
                .expect("a checkout the editor opened");
            tree.on_agent_write(b, "a.txt", b"one\n", "a1", cause("3"), &Landing::landed())
                .unwrap();
            let full = Landing::new(|_| Err(villa::Error::io("no space left on the disk")));
            tree.on_agent_write(b, "a.txt", b"one\ntwo\n", "a1", cause("7"), &full)
                .unwrap();
            let e = full.end(b).unwrap_err();
            assert_eq!(e.message(), "no space left on the disk");
        })
        .await
        .unwrap();
        let (causes, text) = told(&svc).await;
        assert_eq!(text, "one\n");
        assert_eq!(causes, [cause("3")]);
    })
}

/// What the user's holding of the wheel gives back has no line of a file with a secret inside, and says which file it is.
#[test]
fn the_changes_since_a_place_show_no_text_of_a_file_with_a_secret() {
    run(async {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("work");
        eitri::fs::create_dir_all_async(&root).await.unwrap();
        let svc = service(d.path()).await;
        opened(&svc, &root).await;
        let s2 = svc.clone();
        let (diff, tracked) = crate::clock::blocking(move |b| {
            let tree = Sessions::new(s2, alive())
                .of_tree(b, &root)
                .expect("a checkout the editor opened");
            let since = tree.boundary(b, 1.0).unwrap();
            // made up, and in two parts so that no scanner takes the source for a key
            let keyed = concat!("made-up line\nkey AKIA", "ABCDEFGHIJKLMNOP\n");
            // no task: the writes go to the trunk, which holds what the wheel gives back
            let plain = Cause {
                task: None,
                ..cause("3")
            };
            for (name, text) in [("keyed.txt", keyed), ("plain.txt", "plain line\n")] {
                tree.on_agent_write(
                    b,
                    name,
                    text.as_bytes(),
                    "a1",
                    plain.clone(),
                    &Landing::landed(),
                )
                .unwrap();
            }
            tree.changes_since(b, since).unwrap()
        })
        .await
        .unwrap();
        assert!(diff.contains("plain line"), "{diff}");
        assert!(diff.contains("# not shown: keyed.txt"), "{diff}");
        assert!(!diff.contains("ABCDEFGHIJKLMNOP"), "{diff}");
        assert!(!diff.contains("made-up line"), "{diff}");
        assert_eq!(tracked.len(), 2, "{tracked:?}");
    })
}

/// The temporary file of a write that waits for its step is no file of the agent's: a claim that found its name (git
/// lists it as untracked) takes nothing.
#[test]
fn a_claim_leaves_out_the_temporary_file_of_a_write() {
    run(async {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("work");
        eitri::fs::create_dir_all_async(&root).await.unwrap();
        let svc = service(d.path()).await;
        opened(&svc, &root).await;
        let s2 = svc.clone();
        crate::clock::blocking(move |b| {
            let tree = Sessions::new(s2, alive())
                .of_tree(b, &root)
                .expect("a checkout the editor opened");
            let names = [".drgnx-pair-4242-0", "a.txt"].map(str::to_owned);
            for n in &names {
                eitri::fs::write(b, root.join(n), "one\n").unwrap();
            }
            tree.claim(
                b,
                StepClaim {
                    named: &names,
                    plain_git: false,
                    reports: &[],
                    sid: "a1",
                    cause: claimed("5"),
                    end: 11.0,
                    start: None,
                },
            )
            .unwrap();
        })
        .await
        .unwrap();
        let s = svc
            .stream_for(Some(TaskId(7)), &main_of(&svc).await)
            .await
            .unwrap();
        let paths = svc
            .call(move |b, st| st.paths(b, s))
            .await
            .unwrap()
            .unwrap();
        let paths: Vec<PathBuf> = paths.into_keys().collect();
        assert_eq!(paths, [PathBuf::from("a.txt")]);
    })
}

/// The words of a hub where `made-up.secret` is secret and `not-asked.txt` cannot be asked about.
fn some_private() -> crate::streams::Hooks {
    use runstav::methods::files::Privacy;
    crate::streams::Hooks {
        private: Arc::new(|paths: Vec<PathBuf>| {
            let word = |at: &PathBuf| match at.file_name().and_then(|n| n.to_str()) {
                Some("made-up.secret") => Privacy::Denied,
                Some("not-asked.txt") => Privacy::NotKnown,
                _ => Privacy::Normal,
            };
            Ok(paths.iter().map(word).collect())
        }),
        ..crate::streams::Hooks::default()
    }
}

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) {
    let ran = crate::proc::Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status(b)
        .unwrap();
    assert!(ran.success(), "git {args:?}");
}

/// The paths of task 7's stream and the text of each notice.
async fn held_and_told(svc: &Service) -> (Vec<PathBuf>, Vec<String>) {
    let s = svc
        .stream_for(Some(TaskId(7)), &main_of(svc).await)
        .await
        .unwrap();
    let paths = svc
        .call(move |b, st| st.paths(b, s))
        .await
        .unwrap()
        .unwrap();
    let told = svc.call(|_b, st| st.effects()).await.unwrap().unwrap();
    let told = told.into_iter().filter(|e| e.kind == "notice");
    (
        paths.into_keys().collect(),
        told.map(|e| e.payload).collect(),
    )
}

/// A step's claim takes no text of a secret file or of one that nobody can ask about, also not of one that git lists as
/// changed, and the user is told which files the history has no copy of.
#[test]
fn a_claim_takes_no_text_of_a_private_file() {
    run(async {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("work");
        eitri::fs::create_dir_all_async(&root).await.unwrap();
        let svc = service(d.path()).await;
        svc.set_hooks(some_private());
        let repo = root.clone();
        crate::clock::blocking(move |b| {
            git(b, &repo, &["init", "-q", "-b", "main"]);
            for n in ["a.txt", "made-up.secret"] {
                eitri::fs::write(b, repo.join(n), "made-up 1\n").unwrap();
            }
            git(b, &repo, &["add", "."]);
            git(b, &repo, &["commit", "-qm", "one"]);
        })
        .await
        .unwrap();
        opened(&svc, &root).await;
        let s2 = svc.clone();
        crate::clock::blocking(move |b| {
            let tree = Sessions::new(s2, alive())
                .of_tree(b, &root)
                .expect("a checkout the editor opened");
            for n in ["a.txt", "made-up.secret", "not-asked.txt"] {
                eitri::fs::write(b, root.join(n), "made-up 2\n").unwrap();
            }
            let named = ["not-asked.txt".to_owned()];
            tree.claim(
                b,
                StepClaim {
                    named: &named,
                    plain_git: true,
                    reports: &[],
                    sid: "a1",
                    cause: claimed("5"),
                    end: 11.0,
                    start: None,
                },
            )
            .unwrap();
        })
        .await
        .unwrap();
        let (paths, told) = held_and_told(&svc).await;
        assert_eq!(paths, [PathBuf::from("a.txt")]);
        assert_eq!(told.len(), 2, "{told:?}");
        for name in ["made-up.secret", "not-asked.txt"] {
            assert!(told.iter().any(|t| t.contains(name)), "{told:?}");
        }
    })
}

/// The user typed and saved `typed.txt`, and its journal cannot be read now. A step that names it with another file takes the
/// other one only: nobody knows which lines are the user's, so none counts as the agent's.
///
/// Fault: `claim` makes its list of bases before it takes the typing.
#[test]
fn a_claim_leaves_out_a_file_whose_typing_was_not_read_beside_another() {
    run(async {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("work");
        eitri::fs::create_dir_all_async(&root).await.unwrap();
        let svc = service(d.path()).await;
        opened(&svc, &root).await;
        let s2 = svc.clone();
        crate::clock::blocking(move |b| {
            let file = root.join("typed.txt");
            let doc = skra::doc_id_of(&file);
            let dir = skra::Journal::folder(&s2.journals(), doc);
            eitri::fs::create_dir_all(b, &dir).unwrap();
            let seg = skra::Segment::open(b, &dir, "0000.seg").unwrap();
            seg.append(&skra::Record::Text {
                doc,
                path: Some(file.clone()),
                text: Vec::new(),
            })
            .unwrap();
            seg.append(&skra::Record::End).unwrap();
            seg.sync(b).unwrap();
            // the journal goes on in a segment that is no file
            eitri::fs::create_dir_all(b, &dir.join("0001.seg")).unwrap();
            let read = skra::Journal::read_checked(b, &s2.journals(), doc, Default::default());
            assert!(read.is_err(), "the journal cannot be read");
            let tree = Sessions::new(s2, alive())
                .of_tree(b, &root)
                .expect("a checkout the editor opened");
            eitri::fs::write(b, &file, "the user's line\n").unwrap();
            eitri::fs::write(b, root.join("other.txt"), "the agent's line\n").unwrap();
            let named = ["other.txt".to_owned(), "typed.txt".to_owned()];
            tree.claim(
                b,
                StepClaim {
                    named: &named,
                    plain_git: false,
                    reports: &[],
                    sid: "a1",
                    cause: claimed("5"),
                    end: 11.0,
                    start: None,
                },
            )
            .unwrap();
        })
        .await
        .unwrap();
        let (paths, _) = held_and_told(&svc).await;
        assert_eq!(paths, [PathBuf::from("other.txt")]);
    })
}
/// A session's write of a secret file lands, the stream takes neither the text before it nor the written one, and the
/// user is told.
#[test]
fn a_write_of_a_private_file_lands_and_is_not_taken() {
    run(async {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("work");
        eitri::fs::create_dir_all_async(&root).await.unwrap();
        let svc = service(d.path()).await;
        svc.set_hooks(some_private());
        opened(&svc, &root).await;
        let (s2, file) = (svc.clone(), root.join("made-up.secret"));
        let written = crate::clock::blocking(move |b| {
            let tree = Sessions::new(s2, alive())
                .of_tree(b, &root)
                .expect("a checkout the editor opened");
            eitri::fs::write(b, &file, "made-up 1\n").unwrap();
            let at = file.clone();
            let landing = Landing::new(move |b| Ok(eitri::fs::write(b, &at, "made-up 2\n")?));
            tree.on_agent_write(
                b,
                "made-up.secret",
                b"made-up 2\n",
                "a1",
                cause("3"),
                &landing,
            )
            .unwrap();
            landing.end(b).unwrap();
            eitri::fs::read_to_string(b, &file).unwrap()
        })
        .await
        .unwrap();
        assert_eq!(written, "made-up 2\n");
        let (paths, told) = held_and_told(&svc).await;
        assert!(paths.is_empty(), "{paths:?}");
        assert!(
            told.iter().any(|t| t.contains("made-up.secret")),
            "{told:?}"
        );
    })
}
