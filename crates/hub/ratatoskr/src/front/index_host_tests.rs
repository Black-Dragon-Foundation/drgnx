//! The front as the search service's host ([`muninn::host::Host`]): the answers that have logic of their own.
//!
//! test-pattern: plain (A): each row sets the state through the front and asks the port once.

use super::Front;
use crate::store::WorkDb;
use muninn::host::Host;
use runstav::proof::Cap;
use runstav::registry;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use urdr::graph::entity::{self, EntityNew, Origin};
use urdr::graph::{Class, TxMeta, link};

/// A front over a work.db with its graph, in DIR.
async fn front_on(dir: &Path) -> Arc<Front> {
    let at = dir.to_owned();
    let front = crate::clock::blocking(move |b| {
        let work = at.join("work.db");
        norn::schema::make_file(b, &work).unwrap();
        let mut f = Front::new(
            Cap::generate().unwrap(),
            at.join("hub-x.sock"),
            WorkDb::spawn(work.clone()).unwrap(),
            norn::store::CoordDb::spawn(b, work),
        );
        f.shell_env = stofn::shell_env::ShellEnv::isolated(&at);
        Arc::new(f)
    })
    .await
    .unwrap();
    front.start_owners();
    front
}

/// A git repository NAME with one commit, under DIR.
async fn repo(dir: &Path, name: &str) -> PathBuf {
    let root = dir.join(name);
    let at = root.clone();
    crate::clock::blocking(move |b| {
        eitri::fs::create_dir_all(b, &at).unwrap();
        for args in [
            &["init", "-q"][..],
            &["commit", "-q", "--allow-empty", "-m", "one"],
        ] {
            let done = crate::proc::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .current_dir(&at)
                .status(b)
                .unwrap();
            assert!(done.success(), "git {args:?}");
        }
    })
    .await
    .unwrap();
    root
}

fn with_front(f: impl AsyncFnOnce(Arc<Front>, &Path)) {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let front = front_on(dir.path()).await;
        f(front.clone(), dir.path()).await;
        front.end_now().await;
    })
}

#[test]
fn the_index_port_names_a_project_by_its_id_and_its_folder() {
    with_front(async |front, dir| {
        let root = repo(dir, "porch").await;
        let names = Host::project_names(&*front, &root).await.unwrap();
        assert_eq!(names.len(), 2, "{names:?}");
        assert_eq!(names[1], "porch");
    })
}

#[test]
fn the_index_port_says_that_a_sandboxed_job_touched_the_repository() {
    with_front(async |front, dir| {
        let at = dir.to_owned();
        let (_store, db) =
            crate::clock::blocking(move |b| crate::runtime_db::open(b, &at).unwrap())
                .await
                .unwrap();
        let git = crate::runner::git::HubGit::new(
            dir.join("trees"),
            crate::runner::TreeMode::Snapshot,
            Box::new(crate::runner::git::HubPolicy(Arc::downgrade(&front.host()))),
            Some(db),
        );
        let folder = dir.join("worked");
        git.touch(&folder).await.unwrap();
        front.core.runs.set_git(Arc::new(git));
        assert!(Host::is_touched(&*front, &folder).await);
        assert!(!Host::is_touched(&*front, &dir.join("other")).await);
    })
}

#[test]
fn the_index_port_links_a_commit_to_its_task() {
    with_front(async |front, _dir| {
        let meta = TxMeta::new("hub", Class::System, "test");
        let linked = front.writer.db.write(meta, |tx| {
            let mut add = |id: &str, kind: &str, data: Value| {
                entity::create(
                    tx,
                    EntityNew {
                        id: id.into(),
                        kind: kind.into(),
                        project: None,
                        title: None,
                        status: None,
                        body: None,
                        priority: None,
                        assignee: None,
                        data,
                        origin: Origin::Recorded,
                        source: None,
                    },
                )
            };
            let task = add("task:p.md#1", "task", json!({"parent": "plan:p.md"}))?;
            let commit = add("commit:aaaa1111", "commit", json!({"session": "s-7"}))?;
            link::add(
                tx,
                commit.n,
                "implements",
                task.n,
                None,
                Origin::Recorded,
                None,
            )?;
            Ok(())
        });
        linked.await.unwrap();
        let got = Host::commit_links(&*front, vec!["aaaa1111deadbeef".into()]).await;
        let one = got.get("aaaa1111deadbeef").expect("the graph has it");
        assert_eq!(one.task.as_deref(), Some("task:p.md#1"));
        assert_eq!(one.plan.as_deref(), Some("plan:p.md"));
        assert_eq!(one.session.as_deref(), Some("s-7"));
    })
}

/// The `vectors` provider `desk`, and a key for it.
fn key(front: &Front, token: &str) {
    let v: Value = json!({"keys": {"desk": token}});
    assert!((registry::find("gateway/keys").unwrap().decode)(&v).is_ok());
    let keys = runstav::decode::typed::<runstav::methods::gateway::KeysParams>(&v)
        .unwrap()
        .0;
    front.gate.take_keys(keys.keys);
}

fn desk_table(front: &Front) {
    let table: Vec<runstav::methods::gateway::ProviderConfig> = serde_json::from_value(json!([
        {"id": "desk", "kind": "vectors", "base": "http://127.0.0.1:7", "auth": "bearer",
         "messages": false, "caps": ["embed"]}]))
    .unwrap();
    front.gate.apply(&table).unwrap();
}

#[test]
fn the_index_port_changes_its_stamp_when_a_vector_key_changes() {
    with_front(async |front, _dir| {
        desk_table(&front);
        key(&front, "token-1");
        let first = Host::vectors_stamp(&*front);
        key(&front, "token-2");
        assert_ne!(first, Host::vectors_stamp(&*front));
    })
}

#[test]
fn the_index_port_gives_the_base_of_a_provider() {
    with_front(async |front, _dir| {
        desk_table(&front);
        let base = Host::provider_base(&*front, "desk").expect("the table has it");
        assert!(base.starts_with("http://127.0.0.1:7"), "{base}");
        assert_eq!(Host::provider_base(&*front, "absent"), None);
    })
}
