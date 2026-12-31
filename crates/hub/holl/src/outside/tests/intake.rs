//! The intake of the editors' journals as the hub wires it: the hub's own deny list, asked before a file is read, and
//! the intake again when the list changes.
//!
//! test-pattern: world (a hub front over temp folders).

use super::*;
use einherjar::host::Host as _;
use runstav::methods::files::Privacy;

/// The streams service as the hub starts it: with the hub's own deny list, and the intake again when that list changes.
async fn streams_as_the_hub_has_them(w: &World) -> Arc<laekr::streams::Service> {
    let (f, at) = (w.f.clone(), w.dir.path().join("streams"));
    let svc = crate::clock::blocking(move |b| {
        let (bus, disks) = (f.bus.bus().clone(), urdr::disk::Disks::default());
        f.streams.start(b, &at, bus, &disks, &f.tree)
    })
    .await
    .unwrap()
    .unwrap();
    laekr::streams::wire(&w.f, &svc, &w.f.tree);
    svc
}

/// The journal of an editor that opened `path`, which holds `v0\n`, and typed at its end.
async fn typed_in(svc: &laekr::streams::Service, path: PathBuf) {
    typed_by(svc, path, 7, "1").await;
}

/// [`typed_in`] by the run with writer number `run`, typing `text`.
async fn typed_by(svc: &laekr::streams::Service, path: PathBuf, run: u8, text: &'static str) {
    let journals = svc.journals();
    crate::clock::blocking(move |b| {
        eitri::fs::write(b, &path, "v0\n").unwrap();
        let doc = skra::doc_id_of(&path);
        let j = skra::Journal::open(b, &journals, doc).unwrap();
        j.base(b, doc, skra::content_hash(b"v0\n"), Some(&path))
            .unwrap();
        j.append(
            b,
            &skra::Event {
                id: skra::EventId {
                    writer: skra::WriterId([run; 16]),
                    seq: 0,
                },
                parents: skra::Version::default(),
                task: None,
                time_ms: 1,
                op: skra::Op::Insert {
                    doc,
                    pos: 3,
                    text: text.into(),
                },
            },
        )
        .unwrap();
        j.sync(b).unwrap();
    })
    .await
    .unwrap();
}

/// What the trunk has for `mine.rs`, or why it gives none.
async fn mine(svc: &laekr::streams::Service, trunk: skra::StreamId) -> Result<Vec<u8>, String> {
    svc.call(move |b, st| {
        st.text(b, trunk, Path::new("mine.rs"))
            .map(Option::unwrap_or_default)
            .map_err(|e| e.to_string())
    })
    .await
    .unwrap()
}

/// Intake asks the hub's deny list before it reads a file: a file on it is not read, and its text is in no stream.
#[test]
fn intake_reads_no_file_that_the_deny_list_keeps_out() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let w = world().await;
        let _kept = w.search_keeps_out(&[&w.root.join("mine.rs")]).await;
        let svc = streams_as_the_hub_has_them(&w).await;
        let (trunk, _) = svc.open_project(&w.root, "main").await.unwrap();
        typed_in(&svc, w.root.join("mine.rs")).await;
        svc.intake_once().await.unwrap();
        let got = mine(&svc, trunk).await;
        assert!(got.is_err(), "not known, with a reason: {got:?}");
        let events = svc
            .call(move |b, st| st.events(b, trunk, None, &skra::Version::default()))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(events, Vec::new(), "nothing of the file, and no typing");
        w.f.end_now().await;
    });
}

/// While the list has a problem no file is read; the change that ends the problem runs the intake again by itself.
#[test]
fn intake_reads_again_when_the_deny_list_is_right() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let w = world().await;
        let _kept = w.search_keeps_out(&[]).await;
        let list = runstav::paths::config_dir(&runstav::paths::Env::new(
            &[(stig::HOME_VAR, w.dir.path().join("home").to_str().unwrap())],
            rustix::process::geteuid().as_raw(),
        ))
        .join(norn::deny::DENY_FILE);
        let svc = streams_as_the_hub_has_them(&w).await;
        let (trunk, _) = svc.open_project(&w.root, "main").await.unwrap();
        let at = list.clone();
        crate::clock::blocking(move |b| eitri::fs::write(b, at, "{ broken").unwrap())
            .await
            .unwrap();
        typed_in(&svc, w.root.join("mine.rs")).await;
        svc.intake_once().await.unwrap();
        let got = mine(&svc, trunk).await;
        assert!(
            matches!(&got, Err(why) if why.contains("deny list")),
            "{got:?}"
        );
        let (instance, version) = svc
            .call(|_b, st| (st.instance().to_owned(), st.version().unwrap()))
            .await
            .unwrap();
        let mut heard = w.f.bus.bus().subscribe([straumr::Cursor {
            store: straumr::StoreId::from("streams"),
            instance_id: instance,
            version,
        }]);
        crate::clock::blocking(move |b| {
            eitri::fs::write(b, list, r#"{"version":1,"entries":[]}"#).unwrap()
        })
        .await
        .unwrap();
        // the look that the hub's watch of the config folder makes at this word
        w.f.search.refusals(Vec::new()).await.unwrap();
        while mine(&svc, trunk).await != Ok(b"v0\n1".to_vec()) {
            heard.next().await;
        }
        w.f.end_now().await;
    });
}

/// The intake and `files/private` ask one question: the user's list, the names of secret files and git's ignored files
/// make a file private, and so does a list that cannot be read. The hub keeps no text of the typing in a private file.
#[test]
fn one_question_gives_one_answer_for_the_editor_and_the_hub() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let w = world().await;
        let _kept = w.search_keeps_out(&[&w.root.join("mine.rs")]).await;
        let ignore = w.root.join(".gitignore");
        crate::clock::blocking(move |b| eitri::fs::write(b, ignore, "out.log\n").unwrap())
            .await
            .unwrap();
        let svc = streams_as_the_hub_has_them(&w).await;
        let (trunk, _) = svc.open_project(&w.root, "main").await.unwrap();
        let paths: Vec<PathBuf> = ["mine.rs", ".env", "out.log", "free.rs"]
            .iter()
            .map(|n| w.root.join(n))
            .collect();
        for (n, path) in paths.iter().enumerate() {
            typed_by(&svc, path.clone(), n as u8 + 1, "SECRETWORD").await;
        }
        assert_eq!(
            w.f.private(paths.clone()).await.unwrap(),
            [
                Privacy::Denied,
                Privacy::Denied,
                Privacy::Ignored,
                Privacy::Normal
            ]
        );
        svc.intake_once().await.unwrap();
        let events = svc
            .call(move |b, st| st.events(b, trunk, None, &skra::Version::default()))
            .await
            .unwrap()
            .unwrap();
        let typed: Vec<skra::WriterId> = events
            .iter()
            .filter(|e| matches!(&e.op, skra::Op::Insert { text, .. } if text.contains("SECRET")))
            .map(|e| e.id.writer)
            .collect();
        assert_eq!(typed, [skra::WriterId([4; 16])], "of the normal file alone");
        for path in &paths[..3] {
            let (journals, doc) = (svc.journals(), skra::doc_id_of(path));
            let rows = svc
                .call(move |_b, st| st.quarantined(&journals, doc))
                .await
                .unwrap()
                .unwrap();
            assert!(
                matches!(&rows[..], [r] if matches!(r.why, skra::BadWhy::Private { .. })),
                "{path:?}: {rows:?}"
            );
        }
        // nobody can tell what the list keeps out now: not known, which counts as secret
        let list = runstav::paths::config_dir(&runstav::paths::Env::new(
            &[(stig::HOME_VAR, w.dir.path().join("home").to_str().unwrap())],
            rustix::process::geteuid().as_raw(),
        ))
        .join(norn::deny::DENY_FILE);
        crate::clock::blocking(move |b| eitri::fs::write(b, list, "{ broken").unwrap())
            .await
            .unwrap();
        assert_eq!(
            w.f.private(vec![paths[3].clone()]).await.unwrap(),
            [Privacy::NotKnown]
        );
        w.f.end_now().await;
    });
}

/// A link to a secret file, or into a folder of secrets, is secret; a project's own `auth.json` below a folder is not.
#[test]
fn a_link_has_the_secret_name_of_the_file_that_it_leads_to() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let w = world().await;
        let _kept = w.search_keeps_out(&[]).await;
        let root = w.root.clone();
        crate::clock::blocking(move |b| {
            eitri::fs::create_dir_all(b, root.join(".ssh")).unwrap();
            eitri::fs::create_dir_all(b, root.join("locales/en")).unwrap();
            for file in [
                ".env",
                ".ssh/known_hosts",
                "locales/en/auth.json",
                "auth.json",
            ] {
                eitri::fs::write(b, root.join(file), "made up\n").unwrap();
            }
            eitri::fs::symlink(b, ".env", root.join("settings")).unwrap();
            eitri::fs::symlink(b, ".ssh", root.join("keys")).unwrap();
        })
        .await
        .unwrap();
        let paths = [
            "settings",
            "keys/known_hosts",
            "auth.json",
            "locales/en/auth.json",
        ]
        .map(|n| w.root.join(n));
        assert_eq!(
            w.f.private(paths.to_vec()).await.unwrap(),
            [
                Privacy::Denied,
                Privacy::Denied,
                Privacy::Denied,
                Privacy::Normal
            ]
        );
        w.f.end_now().await;
    });
}

/// A file in a folder that is gone, as of a removed worktree, is not known, never normal.
#[test]
fn a_file_of_a_folder_that_is_gone_is_not_known() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let w = world().await;
        let _kept = w.search_keeps_out(&[]).await;
        let path = w.root.join("removed/a.rs");
        assert_eq!(w.f.private(vec![path]).await.unwrap(), [Privacy::NotKnown]);
        w.f.end_now().await;
    });
}

/// A folder that was there with a `.gitignore` of its own and is removed: a file in it is not known, also in the
/// standing worktree. A new folder, and a removed one with no rules of its own, stay judged.
#[test]
fn a_removed_folder_with_rules_of_its_own_stays_unjudged() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let w = world().await;
        use laekr::host::Shown as _;
        let _kept = w.search_keeps_out(&[]).await;
        let root = w.root.clone();
        crate::clock::blocking(move |b| {
            for dir in ["ruled/deep", "plain"] {
                eitri::fs::create_dir_all(b, root.join(dir)).unwrap();
            }
            eitri::fs::write(b, root.join("ruled/deep/.gitignore"), "secret.txt\n").unwrap();
            eitri::fs::write(b, root.join("plain/a.rs"), "a").unwrap();
            git(b, &root, &["add", "."]);
            for dir in ["ruled", "plain"] {
                eitri::fs::remove_dir_all(b, root.join(dir)).unwrap();
            }
        })
        .await
        .unwrap();
        let paths = [
            "ruled/deep/secret.txt",
            "ruled/secret.txt",
            "plain/new.rs",
            "fresh/dir/new.rs",
        ]
        .map(|n| w.root.join(n))
        .to_vec();
        let words = w.f.privacy_below(w.root.clone(), paths).await.unwrap();
        assert_eq!(
            words,
            [
                Privacy::NotKnown,
                Privacy::NotKnown,
                Privacy::Normal,
                Privacy::Normal
            ]
        );
        w.f.end_now().await;
    });
}

/// A new file in folders that are not there yet is judged by the folders that are, for one who works in the standing
/// worktree: the deny list, the names of secrets and what git ignores hold, through a link too.
#[test]
fn a_new_file_in_a_new_folder_is_judged_by_the_folders_that_are() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let w = world().await;
        use laekr::host::Shown as _;
        let _kept = w.search_keeps_out(&[&w.root.join("held/new/a.rs")]).await;
        let root = w.root.clone();
        crate::clock::blocking(move |b| {
            eitri::fs::write(b, root.join(".gitignore"), "build/\n").unwrap();
            eitri::fs::create_dir_all(b, root.join("held")).unwrap();
            eitri::fs::symlink(b, "held", root.join("way")).unwrap();
        })
        .await
        .unwrap();
        let paths = [
            "new/dir/a.rs",
            "new/dir/.env",
            "build/deep/a.rs",
            "held/new/a.rs",
            "way/new/a.rs",
        ]
        .map(|n| w.root.join(n))
        .to_vec();
        let words =
            w.f.privacy_below(w.root.clone(), paths.clone())
                .await
                .unwrap();
        assert_eq!(
            words[..4],
            [
                Privacy::Normal,
                Privacy::Denied,
                Privacy::Ignored,
                Privacy::Denied
            ]
        );
        assert_ne!(words[4], Privacy::Normal, "a link into a denied folder");
        // with no standing worktree the same path stays unjudged
        assert_eq!(
            w.f.private(vec![paths[0].clone()]).await.unwrap(),
            [Privacy::NotKnown]
        );
        let gone = w.root.join("no-such-worktree");
        let path = gone.join("a/b.rs");
        assert_eq!(
            w.f.privacy_below(gone, vec![path]).await.unwrap(),
            [Privacy::NotKnown]
        );
        w.f.end_now().await;
    });
}

/// The folder of a checkout counts in the names of its files: a tool's own `auth.json` in a repository that is such a
/// tool's settings folder is secret.
#[test]
fn a_checkout_folder_that_begins_with_a_dot_counts() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let w = world().await;
        let root = w.root.clone();
        crate::clock::blocking(move |b| {
            eitri::fs::create_dir_all(b, root.join(".tool/.git")).unwrap();
            eitri::fs::create_dir_all(b, root.join(".tool/composer")).unwrap();
            eitri::fs::write(b, root.join(".tool/composer/auth.json"), "made up\n").unwrap();
        })
        .await
        .unwrap();
        let path = w.root.join(".tool/composer/auth.json");
        assert_eq!(w.f.private(vec![path]).await.unwrap(), [Privacy::Denied]);
        w.f.end_now().await;
    });
}

/// A git that gives no answer makes a file not known, never normal.
#[test]
fn a_git_that_gives_no_answer_keeps_the_typing_out() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let w = world().await;
        let _kept = w.search_keeps_out(&[]).await;
        let svc = streams_as_the_hub_has_them(&w).await;
        let (trunk, _) = svc.open_project(&w.root, "main").await.unwrap();
        let config = w.root.join(".git/config");
        crate::clock::blocking(move |b| eitri::fs::write(b, config, "[broken\n").unwrap())
            .await
            .unwrap();
        typed_in(&svc, w.root.join("mine.rs")).await;
        assert_eq!(
            w.f.private(vec![w.root.join("mine.rs")]).await.unwrap(),
            [Privacy::NotKnown]
        );
        svc.intake_once().await.unwrap();
        let got = mine(&svc, trunk).await;
        assert!(
            matches!(&got, Err(why) if why.contains("cannot tell")),
            "{got:?}"
        );
        w.f.end_now().await;
    });
}

/// A tree of an agent's step holds no copy of a file of the hub's deny list.
#[test]
fn a_steps_tree_holds_no_copy_of_a_file_that_the_deny_list_keeps_out() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let w = world().await;
        let _kept = w.search_keeps_out(&[&w.root.join("mine.rs")]).await;
        let dir = w.dir.path().join("checkpoints");
        let checkpoints = crate::private::checkpoints(&w.f, dir);
        let root = w.root.clone();
        crate::clock::blocking(move |b| {
            eitri::fs::write(b, root.join("mine.rs"), "made-up\n").unwrap();
            eitri::fs::write(b, root.join("other.rs"), "fn other() {}\n").unwrap();
            let tree = laekr::snapshot::take(b, &checkpoints, &root, "s1", 1, &[]).unwrap();
            let holds = |name| laekr::snapshot::blob(b, &checkpoints, &root, &tree, name).is_ok();
            assert!(holds("other.rs"));
            assert!(!holds("mine.rs"));
        })
        .await
        .unwrap();
        w.f.end_now().await;
    });
}

/// Typing that the hub did not take yet is found, what an open file has stays, and the typing of one run goes by its
/// writer once the file does not have it. An agent cannot ask.
#[test]
fn typing_goes_by_its_writer_and_an_agent_cannot_ask() {
    use laekr::streams::forget::forget_text;
    use runstav::methods::history::ForgetTextParams;
    const KEY: &str = "demo-key-4711";
    let ask = |text: &str| ForgetTextParams {
        text: hulda::Secret::new(text.to_owned()),
        writer: None,
        from_seq: None,
        delete: false,
        copies: false,
        files: Vec::new(),
        paths: Vec::new(),
    };
    let by = |class| Caller {
        class,
        sid: None,
        job: None,
        conn_id: 0,
    };
    assert!(!format!("{:?}", ask(KEY)).contains(KEY), "no log has it");
    saman::Executor::new(2).unwrap().block_on(async move {
        let w = world().await;
        // the operation list is looked at too: the front has its stores, as the hub's has at its start
        let hub = w.dir.path().join("hub");
        let dirs = crate::graph::StoreDirs {
            home: w.dir.path().join("home"),
            config: w.dir.path().join("config"),
            hub: hub.clone(),
            checkpoints: laekr::snapshot::Checkpoints::unguarded(hub.join("checkpoints")),
        };
        annall::done(w.f.dirs.set(dirs), "intake");
        annall::done(
            w.f.stores.set(runstav::stores::Stores::under(&hub)),
            "intake",
        );
        // with no list to ask, no file is known to be normal and the hub takes no text of it
        let _kept = w.search_keeps_out(&[]).await;
        let svc = streams_as_the_hub_has_them(&w).await;
        let (trunk, _) = svc.open_project(&w.root, "main").await.unwrap();
        let path = w.root.join("mine.rs");
        typed_by(&svc, path.clone(), 7, KEY).await;
        let user = by(Class::User);
        let found = forget_text(&*w.f, &user, ask(KEY)).await.unwrap();
        assert_eq!(found.files.len(), 1, "{found:?}");
        assert!(found.files[0].live, "the editor's text has it");

        // the user lets the text go: the typing is taken back, and then it goes
        let journals = svc.journals();
        crate::clock::blocking(move |b| {
            let doc = skra::doc_id_of(&path);
            let id = |seq| skra::EventId {
                writer: skra::WriterId([7; 16]),
                seq,
            };
            let j = skra::Journal::open(b, &journals, doc).unwrap();
            let undone = skra::Event {
                id: id(1),
                parents: skra::Version::of(vec![id(0)]),
                task: None,
                time_ms: 2,
                op: skra::Op::Delete {
                    doc,
                    pos: 3,
                    len: KEY.len(),
                    text: KEY.into(),
                },
            };
            j.append(b, &undone).unwrap();
            j.sync(b).unwrap();
        })
        .await
        .unwrap();
        let typed = ForgetTextParams {
            writer: Some("07".repeat(16)),
            from_seq: Some(0),
            delete: true,
            ..ask("")
        };
        let did = forget_text(&*w.f, &user, typed).await.unwrap();
        assert!(did.clean && !did.files.is_empty(), "{did:?}");
        let events = svc
            .call(move |b, st| st.events(b, trunk, None, &skra::Version::default()))
            .await
            .unwrap()
            .unwrap();
        assert!(!events.is_empty());
        assert!(!format!("{events:?}").contains(KEY));
        let agent = by(Class::Agent);
        let refused = forget_text(&*w.f, &agent, ask(KEY)).await;
        refused.expect_err("an agent cannot ask");
        w.f.end_now().await;
    });
}
