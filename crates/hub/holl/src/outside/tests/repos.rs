//! The deny list between two repositories.

use super::*;

/// Two checkouts on one trunk (`other` is made a worktree of the agent's repository, on the same branch). Pattern D.
/// Catches: an agent in one checkout reads there a file of the
/// other one that the user keeps out, also when both have a file with that name, and also through a fork; and an agent that
/// cannot read the files of its own checkout.
#[test]
fn an_agent_gets_no_denied_file_of_another_project_on_the_same_branch() {
    saman::entry(|b2| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            w.bind("claude", &w.root, "worker").await;
            let a = w.attach(b2, &w.root).await;
            let id = a.who.id().unwrap().to_owned();
            let (f, at) = (w.f.clone(), w.dir.path().join("streams"));
            let svc = crate::clock::blocking(move |b| {
                let (bus, disks) = (f.bus.bus().clone(), urdr::disk::Disks::default());
                f.streams.start(b, &at, bus, &disks, &f.tree)
            })
            .await
            .unwrap()
            .unwrap();
            let linked = w.root.join(".git/worktrees/other");
            eitri::fs::create_dir_all(b2, &linked).unwrap();
            eitri::fs::write(b2, linked.join("commondir"), "../..\n").unwrap();
            eitri::fs::write(b2, linked.join("HEAD"), "ref: refs/heads/main\n").unwrap();
            eitri::fs::remove_dir_all(b2, w.other.join(".git")).unwrap();
            let link = format!("gitdir: {}\n", linked.display());
            eitri::fs::write(b2, w.other.join(".git"), link).unwrap();
            // only the agent's project is open in the editor: nothing else tells the hub of the other one
            let (trunk, _) = svc.open_project(&w.root, "main").await.unwrap();
            let _kept = w
                .search_keeps_out(&[
                    &w.other.join("secret.txt"),
                    &w.other.join("both.txt"),
                    &w.other.join("moved.txt"),
                ])
                .await;
            claimed(&svc, &w.root, &id, &[("own.txt", "own\n"), ("both.txt", "mine\n")]).await;
            claimed(&svc, &w.other, "a1", &[("secret.txt", "canary one\n"), ("free.txt", "free\n")]).await;
            // the trunk has the document of the agent's project at this path, and the other project's text goes in it
            claimed(&svc, &w.other, "a1", &[("both.txt", "canary two\n")]).await;
            from_nowhere(&svc, trunk, &[("old.txt", "canary three\n")]).await;
            // the agent itself wrote in the other project (it worked there, or a job of it did), and is in its own one now
            claimed(&svc, &w.other, &id, &[("moved.txt", "canary four\n")]).await;
            // a conflict in the denied file: its row has the texts of both sides
            let total = svc
                .call(move |b, st| -> villa::Result<usize> {
                    let all = st.events(b, trunk, None, &skra::Version::default())?;
                    let doc = st.paths(b, trunk)?[Path::new("secret.txt")];
                    let wrote = |e: &&skra::Event| matches!(&e.op, skra::Op::Insert { doc: d, .. } if *d == doc);
                    let side = all.iter().find(wrote).expect("its text").id;
                    let hub = st.hub_writer();
                    let conflict = skra::Event {
                        id: skra::EventId { writer: hub, seq: st.next_seq(hub)? },
                        parents: skra::Version::default(),
                        task: None,
                        time_ms: 0,
                        op: skra::Op::Conflict {
                            doc,
                            base: skra::Version::default(),
                            sides: [vec![side], vec![]],
                            lines: 0..1,
                        },
                    };
                    st.take(b, trunk, &[conflict], &spor::Cause::default(), spor::TakeFrom::Tool)?;
                    assert_eq!(st.conflicts(b, trunk)?.len(), 1);
                    Ok(st.events(b, trunk, None, &skra::Version::default())?.len())
                })
                .await
                .unwrap()
                .unwrap();
            let main = svc.repo_branch_at(&w.root).await.unwrap();
            let fork = svc.stream_for(Some(skra::TaskId(7)), &main).await.unwrap();
            let canary = "canary".bytes().map(|b| format!("{b:02x}")).collect::<String>();
            // a conflict is of its own stream: the fork has the texts, not the conflict
            for (stream, conflicts) in [(trunk.0, 1), (fork.0, 0)] {
                let text = async |path: &str| {
                    let p = json!({"stream": stream, "path": path});
                    w.exec(&id, "streams/text", p).await
                };
                let own = text("own.txt").await.unwrap();
                assert_eq!(own["text"], "own\n", "stream {stream}: its own checkout's");
                let free = text("free.txt").await.unwrap();
                assert_eq!(free["text"], "free\n", "stream {stream}: the list lets it through");
                let no_project = "does not know which project";
                for path in ["secret.txt", "both.txt", "moved.txt"] {
                    let denied = text(path).await.unwrap_err();
                    let by_the_list = denied.contains("deny-list") && !denied.contains(no_project);
                    assert!(by_the_list, "stream {stream}: {path}: {denied}");
                }
                let unknown = text("old.txt").await.unwrap_err();
                assert!(unknown.contains(no_project), "stream {stream}: {unknown}");
                let p = json!({"stream": stream});
                // these are a hub session's only: called as the hub does it for one, in this agent's checkout
                let hub_session = agent(&id);
                let asked = serde_json::from_value(p.clone()).unwrap();
                let events = laekr::streams::methods::events(&*w.f, &hub_session, asked).await;
                let events = serde_json::to_value(events.unwrap()).unwrap();
                let shown = events["events"].as_array().unwrap();
                assert!(!shown.is_empty(), "stream {stream}: the events of its own files");
                assert!(!events.to_string().contains(&canary), "stream {stream}: {events}");
                let kept = events["kept_out"].as_u64().unwrap() as usize;
                assert_eq!(shown.len() + kept, total - 1 + conflicts, "stream {stream}: each event is shown or counted");
                // each file is longer than this, so the status names each of them, but for the ones kept out
                let setting = json!({"stream": stream, "key": "merge.coarse-above", "value": 1, "req": format!("r{stream}")});
                let setting = serde_json::from_value(setting).unwrap();
                svc.setting_set("user", setting).await.unwrap();
                let asked = serde_json::from_value(p).unwrap();
                let status = laekr::streams::methods::status(&*w.f, &hub_session, asked).await;
                let status = serde_json::to_value(status.unwrap()).unwrap();
                assert_eq!(status["conflicts"], json!([]), "stream {stream}: {status}");
                let coarse = status["coarse"].as_array().unwrap();
                assert_eq!(coarse.len(), 2, "stream {stream}: own.txt and free.txt: {status}");
                assert_eq!(status["kept_out"], 4 + conflicts, "stream {stream}: four files, and the conflict: {status}");
            }
            let asked = serde_json::from_value(json!({"root": w.root})).unwrap();
            let list = laekr::streams::methods::list(&*w.f, &agent(&id), asked).await;
            let list = serde_json::to_string(&list.unwrap()).unwrap();
            assert!(list.contains("main"), "{list}");
            for name in ["canary", "secret.txt", "both.txt", "moved.txt"] {
                assert!(!list.contains(name), "{list}");
            }
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// Two repositories of their own, both on `main`. Pattern D.
/// Catches: a file that the user keeps out in one repository also kept from an agent in the other, which has a file with
/// that name.
#[test]
fn a_denied_file_of_one_repository_leaves_the_same_name_of_another_served() {
    saman::entry(|b2| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            w.bind("claude", &w.root, "worker").await;
            let a = w.attach(b2, &w.root).await;
            let id = a.who.id().unwrap().to_owned();
            let (f, at) = (w.f.clone(), w.dir.path().join("streams"));
            let svc = crate::clock::blocking(move |b| {
                let (bus, disks) = (f.bus.bus().clone(), urdr::disk::Disks::default());
                f.streams.start(b, &at, bus, &disks, &f.tree)
            })
            .await
            .unwrap()
            .unwrap();
            let (trunk, _) = svc.open_project(&w.root, "main").await.unwrap();
            let (beside, _) = svc.open_project(&w.other, "main").await.unwrap();
            assert_ne!(trunk, beside, "each repository has its own trunk");
            let _kept = w.search_keeps_out(&[&w.other.join("both.txt")]).await;
            claimed(&svc, &w.root, &id, &[("both.txt", "mine\n")]).await;
            claimed(&svc, &w.other, "a1", &[("both.txt", "theirs\n")]).await;
            let p = json!({"stream": trunk.0, "path": "both.txt"});
            let got = w.exec(&id, "streams/text", p).await.unwrap();
            assert_eq!(got["text"], "mine\n");
            w.f.end_now().await;
        })
    })
    .unwrap();
}
