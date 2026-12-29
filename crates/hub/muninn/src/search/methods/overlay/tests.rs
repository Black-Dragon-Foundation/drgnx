#[cfg(feature = "test-hooks")]
use super::super::engine::tests::git;
use super::super::engine::tests::repo;
use super::super::kit_tests::{FakeHost, env_of, rig};
use super::super::{Hub, w};
use super::{EDITOR_WAIT, editor_texts, lag_line};
use crate::host::{EditorTexts, WhyNotKnown};
use serde_json::json;
use std::path::Path;
use std::sync::Arc;

/// The answer of HOST's hub to a text query for the one line of the repository ROOT, and its outline of that file.
async fn asked(hub: &Hub, host: &Arc<FakeHost>, root: &Path) -> (w::QueryAnswer, w::OutlineAnswer) {
    let text = root.parent().unwrap().to_string_lossy();
    let q = json!({"root": root, "text": text, "mode": "text", "scope": "all"});
    let o = json!({"root": root, "path": "a.txt"});
    (
        hub.query(&**host, &serde_json::from_value(q).unwrap())
            .await
            .unwrap(),
        hub.outline(&**host, serde_json::from_value(o).unwrap())
            .await
            .unwrap(),
    )
}

fn whys(view: &w::QueryView) -> Vec<&str> {
    view.lags.iter().map(|l| l.why.as_str()).collect()
}

/// The editor's unsaved text cannot be read: each answer still comes, from the saved text, and says so. It is not complete,
/// and it does not repeat the error, which names a file that the deny-list can keep out. With journals that name no file the
/// answer stays exact and tells their number.
#[test]
fn an_answer_says_what_it_could_not_read_of_the_editor() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let (hub, host, _runtime, _kept) = rig(dir.path()).await;
            let root = repo(b, dir.path());
            let (before, outline) = asked(&hub, &host, &root).await;
            assert!(before.complete && before.exact.len() == 1, "{before:?}");
            assert_eq!(whys(&before.view), Vec::<&str>::new());
            let parses = whys(&outline.fresh.view).len();

            *saman::lock(&host.editor) = Ok(EditorTexts {
                texts: Vec::new(),
                unplaced: vec![7, 9],
                unknown: Vec::new(),
            });
            let (told, outline) = asked(&hub, &host, &root).await;
            assert_eq!((told.view.unplaced, told.complete), (2, true), "{told:?}");
            assert_eq!(whys(&told.view), Vec::<&str>::new());
            assert_eq!(outline.fresh.view.unplaced, 2);
            assert_eq!(whys(&outline.fresh.view).len(), parses);

            *saman::lock(&host.editor) = Ok(EditorTexts {
                texts: Vec::new(),
                unplaced: Vec::new(),
                unknown: vec![("a.txt".into(), "it changed outside".into())],
            });
            let (marked, outline) = asked(&hub, &host, &root).await;
            assert_eq!(marked.exact, before.exact);
            assert_eq!(whys(&marked.view), ["text-not-known"]);
            assert_eq!(marked.view.lags[0].files, ["a.txt"]);
            assert!(
                whys(&outline.fresh.view).contains(&"text-not-known"),
                "{outline:?}"
            );

            *saman::lock(&host.editor) = Err("/r/kept-out.txt: a record is set aside".to_owned());
            let (unread, outline) = asked(&hub, &host, &root).await;
            assert_eq!(unread.exact, before.exact);
            assert_eq!(whys(&unread.view), ["editor-unread"]);
            assert!(!unread.complete, "{unread:?}");
            assert!(
                whys(&outline.fresh.view).contains(&"editor-unread"),
                "{outline:?}"
            );
            for answer in [json!(unread).to_string(), json!(outline).to_string()] {
                assert!(!answer.contains("kept-out"), "{answer}");
            }
            hub.close_projects().await;
            host.end().await;
        })
    })
    .unwrap();
}

/// A file whose text in the editor is not known is named, but not one that the search keeps out, by the user's list or by
/// its name: nobody hears of it, and the answer is as complete as it is without the file. A file that git ignores is missed
/// only by a question that asks for such files.
#[test]
fn a_file_that_the_search_keeps_out_is_not_named_as_not_known() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let root = repo(b, dir.path());
            let config = runstav::paths::config_dir(&env_of(dir.path()));
            eitri::fs::create_dir_all(b, &config).unwrap();
            let listed = json!({"version": 1, "entries": [{"kind": "file", "path": root.join("listed.txt")}]});
            let at = config.join("personal-notes-deny.json");
            eitri::fs::write_mode(b, at, listed.to_string(), 0o600).unwrap();
            let (hub, host, _runtime, _kept) = rig(dir.path()).await;
            let editor = |names: &[&str]| {
                let of = |name: &&str| {
                    let why = WhyNotKnown {
                        words: "typed".to_owned(),
                        ignored: *name == "out.log",
                    };
                    (name.to_string(), why)
                };
                *saman::lock(&host.editor) = Ok(EditorTexts {
                    unknown: names.iter().map(of).collect(),
                    ..EditorTexts::default()
                });
            };
            let named = async |ignored: bool| {
                let q = json!({"root": root, "text": "any", "mode": "text", "scope": "all", "include_ignored": ignored});
                let q = serde_json::from_value(q).unwrap();
                let a = hub.query(&*host, &q).await.unwrap();
                let files: Vec<String> = a.view.lags.iter().flat_map(|l| l.files.clone()).collect();
                (files, a.complete)
            };
            let none = Vec::<String>::new();

            editor(&[".env", "auth.json", "listed.txt"]);
            for ignored in [false, true] {
                assert_eq!(named(ignored).await, (none.clone(), true), "{ignored}");
            }
            editor(&["out.log"]);
            assert_eq!(named(false).await, (none.clone(), true));
            assert_eq!(named(true).await, (vec!["out.log".to_owned()], false));
            editor(&[".env", "a.txt", "listed.txt", "out.log"]);
            assert_eq!(named(false).await, (vec!["a.txt".to_owned()], false));
            hub.close_projects().await;
            host.end().await;
        })
    })
    .unwrap();
}

/// Catches: while the index of a second worktree is made, its questions are answered from the main checkout's index, and they
/// got the main checkout's unsaved text too (the editor's, and the asking session's). The texts are the ones of the checkout
/// that is asked about, in each state of its index: not opened, held in its first pass, and ready.
#[cfg(feature = "test-hooks")]
#[test]
fn a_question_gets_the_unsaved_text_of_its_own_checkout_also_while_its_index_is_made() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let (hub, host, _runtime, _kept) = rig(dir.path()).await;
            let main = eitri::fs::canonicalize(b, repo(b, dir.path())).unwrap();
            git(b, &main, &["worktree", "add", "-q", "-b", "wt", "../wt"]);
            let tree = eitri::fs::canonicalize(b, main.join("../wt")).unwrap();
            // the index of the main checkout is ready
            asked(&hub, &host, &main).await;
            let project = hub.project(&*host, &main).await.unwrap();
            project.set_gate_wait(std::time::Duration::ZERO);
            let hold = project.hold_tree_job();

            // the texts that a question about AT with SESSION finds, for the user's text and the session's one
            let found = async |at: &Path, session: Option<&str>| {
                let mut out = Vec::new();
                for text in ["typed_zulu", "agent_zulu"] {
                    let mut q = json!({"root": at, "text": text, "mode": "text", "scope": "all"});
                    if let Some(session) = session {
                        q["session"] = json!(session);
                    }
                    let a = hub
                        .query(&*host, &serde_json::from_value(q).unwrap())
                        .await
                        .unwrap();
                    out.extend(a.exact.iter().map(|_| text));
                }
                out
            };
            let text = |s: &str| std::sync::Arc::<[u8]>::from(s.as_bytes());
            *saman::lock(&host.editor) = Ok(EditorTexts {
                texts: vec![("a.txt".into(), text("typed_zulu\n"))],
                unplaced: Vec::new(),
                unknown: Vec::new(),
            });
            *saman::lock(&host.overlay) = vec![(
                "b.txt".into(),
                hrafn::aside::Body::Text(text("agent_zulu\n")),
            )];
            let mut wrong = Vec::new();
            for state in ["not opened", "held", "ready"] {
                match state {
                    "held" => hold.reached(1).await,
                    "ready" => {
                        hold.let_go();
                        // the question waits for the index, however slow the machine is
                        project.set_gate_wait(std::time::Duration::from_secs(60));
                    }
                    _ => {}
                }
                for (held, other) in [(&main, &tree), (&tree, &main)] {
                    *saman::lock(&host.held_in) = Some(held.clone());
                    for (at, own) in [(held, true), (other, false)] {
                        let all: [(_, &[&str]); 2] = [
                            (None, &["typed_zulu"]),
                            (Some("s1"), &["typed_zulu", "agent_zulu"]),
                        ];
                        for (session, texts) in all {
                            let got = found(at, session).await;
                            if got != if own { texts } else { &[] } {
                                wrong.push(format!(
                                    "{state}: held in {held:?}, {session:?} asked about {at:?}: {got:?}"
                                ));
                            }
                        }
                    }
                }
                let (answer, _) = asked(&hub, &host, &tree).await;
                if (answer.view.state == "seeding") != (state != "ready") {
                    wrong.push(format!("{state}: {}", answer.view.state));
                }
            }
            hub.close_projects().await;
            host.end().await;
            // after the end: a hold that nobody lets go keeps the project from its end
            assert_eq!(wrong, Vec::<String>::new());
        })
    })
    .unwrap();
}

/// Unsaved is a text that the file of its own checkout does not have. While the main checkout answers for a worktree, a file
/// of the main checkout with the same bytes does not make the worktree's text a saved one.
#[cfg(feature = "test-hooks")]
#[test]
fn an_unsaved_text_is_compared_with_the_file_of_its_own_checkout() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let (hub, host, _runtime, _kept) = rig(dir.path()).await;
            let main = eitri::fs::canonicalize(b, repo(b, dir.path())).unwrap();
            git(b, &main, &["worktree", "add", "-q", "-b", "wt", "../wt"]);
            let tree = eitri::fs::canonicalize(b, main.join("../wt")).unwrap();
            // the worktree has no such file
            eitri::fs::write(b, main.join("c.txt"), "same_zulu\n").unwrap();
            asked(&hub, &host, &main).await;
            let project = hub.project(&*host, &main).await.unwrap();
            project.set_gate_wait(std::time::Duration::ZERO);
            let hold = project.hold_tree_job();
            *saman::lock(&host.held_in) = Some(tree.clone());
            *saman::lock(&host.editor) = Ok(EditorTexts {
                texts: vec![("c.txt".into(), Arc::from(&b"same_zulu\n"[..]))],
                unplaced: Vec::new(),
                unknown: Vec::new(),
            });
            let q = json!({"root": tree, "text": "same_zulu", "mode": "text", "scope": "all"});
            let q = serde_json::from_value(q).unwrap();
            let answer = hub.query(&*host, &q).await.unwrap();
            hold.let_go();
            hub.close_projects().await;
            host.end().await;
            assert_eq!(answer.view.state, "seeding");
            let sources: Vec<_> = answer.exact.iter().map(|hit| hit.source).collect();
            assert_eq!(sources, [Some(w::TextSource::Unsaved)], "{answer:?}");
        })
    })
    .unwrap();
}

/// A read of the editor's texts that does not end holds no query for longer than its limit.
#[test]
fn a_query_waits_for_the_editors_texts_no_longer_than_its_limit() {
    crate::clock::on_virtual(async {
        let asked = crate::clock::spawn("test:editor", async {
            editor_texts(std::future::pending()).await.is_none()
        });
        crate::clock::advance(EDITOR_WAIT - std::time::Duration::from_millis(1)).await;
        assert!(!asked.is_finished(), "the limit is not over");
        crate::clock::advance(std::time::Duration::from_millis(1)).await;
        assert!(asked.is_finished(), "the limit is over");
        assert!(asked.await.unwrap(), "no texts");
    });
}

/// A ranked answer names the changed files that it did not rank by meaning, as a count and the names (at most ten),
/// never as a silent gap; with none it adds nothing.
#[test]
fn the_lag_line_names_the_files_that_a_ranked_answer_did_not_rank() {
    assert_eq!(lag_line(&[]), "");
    assert_eq!(
        lag_line(&["src/a.rs".to_owned()]),
        "; 1 changed file not ranked by meaning (search exact or symbols): src/a.rs"
    );
    let many: Vec<String> = (10..22).map(|i| format!("f{i}.rs")).collect();
    let line = lag_line(&many);
    assert!(line.starts_with("; 12 changed files not ranked"), "{line}");
    assert!(
        line.contains("f19.rs") && !line.contains("f20.rs"),
        "{line}"
    );
    assert!(line.ends_with(", and 2 more"), "{line}");
}
