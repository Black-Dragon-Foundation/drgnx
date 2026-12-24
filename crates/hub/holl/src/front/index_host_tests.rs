//! The front as the search service's host ([`muninn::host::Host`]): the answers that have logic of their own.
//!
//! test-pattern: plain (A): each row sets the state through the front and asks the port once.

use super::Front;
use super::index::linked::Line;
use super::index::linked::tests::keep;
use crate::link::Link;
use crate::projects::State;
use crate::service_child::{Handler, NoCalls, Served};
use crate::services::Boxed;
use crate::store::WorkDb;
use hattr::host::Reader;
use hattr::overrides::Override;
use muninn::far::FarHost;
use muninn::host::{Host, OpenFail, ProjectMove};
use runstav::proof::Cap;
use runstav::registry;
use runstav::service::LinkCaller;
use runstav::wire::Error;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use urdr::graph::entity::{self, EntityNew, Origin};
use urdr::graph::{Class, TxMeta, link};

/// A front over a work.db with its graph, in DIR.
pub(super) async fn front_on(dir: &Path) -> Arc<Front> {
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
fn the_index_port_gives_the_names_of_a_projects_settings_with_its_files_read() {
    with_front(async |front, dir| {
        let root = repo(dir, "porch").await;
        let file = root.join(".drgnx/settings.toml");
        crate::clock::blocking(move |b| {
            eitri::fs::create_dir_all(b, file.parent().unwrap()).unwrap();
            eitri::fs::write(b, &file, "search.off = true\n").unwrap();
        })
        .await
        .unwrap();
        let names = Host::settings_of(&*front, &root).await.unwrap();
        assert_eq!(names.len(), 2, "{names:?}");
        assert_eq!(names[1], "porch");
        // no client asked for the project before
        let off = Reader::reads(&*front).read_strict("search.off", &names[0]);
        assert_eq!(off.unwrap(), (json!(true), true));
    })
}

/// Catches: a project that ended the search two times and that its user cannot get back, and one that a question gets back.
#[test]
fn only_the_users_ask_for_its_index_opens_a_project_that_ended_the_search() {
    with_front(async |front, dir| {
        let root = repo(dir, "porch").await;
        let id = front.door().identify(&root).await.unwrap().id;
        for handled in [false, true] {
            let opens = ProjectMove::Opens { root: root.clone() };
            let begun = Host::project_moved(&*front, &id, opens).await;
            assert!(begun.is_ok(), "{begun:?}");
            assert_eq!(front.opens.index_ended(), handled);
        }
        let ask = async |method: &str, params: Value| {
            let (p, _) = (registry::find(method).unwrap().decode)(&params).unwrap();
            let answer = super::index::serve(&front, p).await;
            assert!(
                answer.ok().expect("a row of the search").is_err(),
                "no search runs"
            );
            let state = front.opens.read(|l| l.get(&id).unwrap().state);
            matches!(state, State::Opening { sent: false, .. })
        };
        assert!(!ask("search/symbols", json!({"root": root, "name": "x"})).await);
        // its words name the way back
        let state = front.opens.read(|l| l.get(&id).unwrap().state);
        let State::Closed { why } = state else {
            panic!("{state:?}");
        };
        assert!(why.to_string().contains("`ratatoskr search index ROOT`"));
        assert!(ask("search/index", json!({"root": root})).await);
    })
}

/// Catches: packs that the user loads again, and a hub that goes on with its old grammars while the search has the new ones.
#[test]
fn the_index_port_loads_the_hubs_own_parsers_again() {
    with_front(async |front, dir| {
        let env = runstav::paths::Env::new(
            &[(stig::HOME_VAR, dir.to_str().unwrap())],
            rustix::process::geteuid().as_raw(),
        );
        let (home, config) = (dir.to_owned(), runstav::paths::config_dir(&env));
        let deny = crate::clock::blocking(move |b| norn::deny::SharedDeny::load(b, &home, &config))
            .await
            .unwrap();
        let parsers = Arc::new(hrafn::chunk::Parsers::text_only());
        let disks = urdr::disk::Disks::default();
        front.search.open(&env, deny, parsers.clone(), disks);
        let before = parsers.current().stamp().to_owned();
        Host::packs_loaded(&*front).await.unwrap();
        assert_ne!(parsers.current().stamp(), before);
    })
}

/// Catches: a model that is installed, or the user's Retry now, of which the hub's entity embedder never hears; and a Retry
/// now that only reads the chain again, so that an embedder that is down waits on.
#[test]
fn the_index_port_wakes_the_entity_embedder() {
    with_front(async |front, _dir| {
        let entities = front.search.entities();
        for retry in [false, true] {
            Host::chain_moved(&*front, retry);
            let mut now = std::task::Context::from_waker(std::task::Waker::noop());
            assert!(std::pin::pin!(entities.told()).poll(&mut now).is_ready());
            assert_eq!(entities.take_retry(), retry);
        }
    })
}

/// Catches: a page of the embedders that says nothing of the ones the hub asks for its records.
#[test]
fn the_index_port_shows_the_chain_of_the_entity_embedder() {
    with_front(async |front, _dir| {
        let entities = front.search.entities();
        assert_eq!(Host::chain_entries(&*front).await.unwrap(), []);
        let label = muninn::embed::Label {
            model: "tei:desk".into(),
            label: "the desk".into(),
        };
        let row = (label, muninn::chain::Health::Answering);
        saman::lock(&entities.view).push(row);
        let shown = Host::chain_entries(&*front).await.unwrap();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].label, "the desk");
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
        let first = Host::providers(&*front, Vec::new()).await;
        assert_eq!(first.vectors.len(), 1);
        assert_eq!(first.vectors[0].url, "http://127.0.0.1:7");
        key(&front, "token-2");
        let second = Host::providers(&*front, Vec::new()).await;
        assert_ne!(first.vectors_stamp, second.vectors_stamp);
    })
}

/// The steps of one project through PORT, in the order of their calls, whoever awaits an answer and when. It reads only what
/// PORT answers, so it holds for each port to the hub, in this process or over a link. An `Opens` of a project that opens
/// or is open answers the epoch that it has, and one of a closed project the next epoch.
async fn steps_count_from_their_calls(port: &dyn Host, root: &Path) {
    let opens = || ProjectMove::Opens { root: root.into() };
    let fails = |epoch| ProjectMove::OpenFailed {
        epoch,
        why: OpenFail::Index,
    };
    assert_eq!(port.project_moved("p1", opens()).await, Ok(Some(1)));
    // as a drop tells it: nobody waits for the answer
    drop(port.project_moved("p1", fails(1)));
    let after = port.project_moved("p1", opens()).await;
    assert_eq!(after, Ok(Some(2)), "the step that was dropped is lost");

    // two calls, the answers awaited the other way round
    let failed = port.project_moved("p1", fails(2));
    let next = port.project_moved("p1", opens());
    assert_eq!(next.await, Ok(Some(3)));
    assert_eq!(failed.await, Ok(None));
    assert_eq!(port.project_moved("p1", opens()).await, Ok(Some(3)));
}

/// A step of an opening that has ended does nothing to the opening that came after it. As
/// [`steps_count_from_their_calls`], it reads only what PORT answers.
async fn late_steps_change_nothing(port: &dyn Host, root: &Path) {
    let opens = || ProjectMove::Opens { root: root.into() };
    let why = OpenFail::Index;
    let tell = async |m| annall::done(port.project_moved("p1", m).await, "a step");
    assert_eq!(port.project_moved("p1", opens()).await, Ok(Some(1)));
    tell(ProjectMove::OpenFailed { epoch: 1, why }).await;
    assert_eq!(port.project_moved("p1", opens()).await, Ok(Some(2)));
    tell(ProjectMove::Opened { epoch: 1 }).await;
    tell(ProjectMove::Closed { epoch: 1 }).await;
    // it still opens: it can end well
    let opened = port.project_moved("p1", ProjectMove::Opened { epoch: 2 });
    assert_eq!(opened.await, Ok(Some(2)));
    tell(ProjectMove::OpenFailed { epoch: 1, why }).await;
    tell(ProjectMove::Closed { epoch: 1 }).await;
    assert_eq!(port.project_moved("p1", opens()).await, Ok(Some(2)));
}

#[test]
fn a_step_of_a_project_counts_from_its_call() {
    with_front(async |front, dir| steps_count_from_their_calls(&*front, &dir.join("p")).await)
}

#[test]
fn a_late_step_of_an_earlier_opening_does_not_pass_a_later_one() {
    with_front(async |front, dir| late_steps_change_nothing(&*front, &dir.join("p")).await)
}

/// A search that answers nothing, and gives the test its end of the link.
struct Silent {
    linked: tokio::sync::mpsc::UnboundedSender<Arc<Link>>,
}

impl Handler for Silent {
    fn call(
        self: Arc<Self>,
        method: String,
        params: Value,
        caller: Option<LinkCaller>,
    ) -> Boxed<'static, Result<Served, Error>> {
        Arc::new(NoCalls).call(method, params, caller)
    }

    fn linked(&self, link: Arc<Link>) {
        saman::delivered(self.linked.send(link), "test: the link of the search");
    }
}

/// F with the port to FRONT as the process of the search has it: over the link of its service.
async fn over_the_link(front: &Arc<Front>, f: impl AsyncFnOnce(&dyn Host)) {
    let (linked, mut links) = tokio::sync::mpsc::unbounded_channel();
    keep(front, move || {
        Arc::new(Silent {
            linked: linked.clone(),
        })
    });
    let link = crate::clock::real_timeout(Duration::from_secs(10), links.recv())
        .await
        .expect("in time")
        .expect("a link");
    let port = FarHost::new(
        Arc::new(Line(link)),
        Reader::reads(&**front),
        front.bus.bus().clone(),
        saman::Cancel::new(),
    );
    f(&port).await;
}

#[test]
fn a_step_of_a_project_over_the_link_counts_from_its_call() {
    with_front(async |front, dir| {
        over_the_link(&front, async |port| {
            steps_count_from_their_calls(port, &dir.join("p")).await;
        })
        .await
    })
}

#[test]
fn a_late_step_over_the_link_does_not_pass_a_later_opening() {
    with_front(async |front, dir| {
        over_the_link(&front, async |port| {
            late_steps_change_nothing(port, &dir.join("p")).await;
        })
        .await
    })
}

/// Many steps with nobody who waits for their answers: the list has the last one, and each answer that is waited for has the
/// epoch of its own opening.
#[test]
fn two_hundred_steps_over_the_link_keep_their_order() {
    with_front(async |front, dir| {
        over_the_link(&front, async |port| {
            let root = dir.join("p");
            for epoch in 1..=200 {
                let opens = port.project_moved("p1", ProjectMove::Opens { root: root.clone() });
                let why = OpenFail::Index;
                drop(port.project_moved("p1", ProjectMove::OpenFailed { epoch, why }));
                assert_eq!(opens.await, Ok(Some(epoch)));
            }
        })
        .await
    })
}

/// The user's other settings stay when the search sets its own, and a second answer replaces the first.
#[test]
fn a_setting_of_the_search_replaces_only_the_one_of_its_name() {
    let rig = async |front: Arc<Front>, dir: &Path| {
        let at = dir.to_owned();
        let (_store, db) =
            crate::clock::blocking(move |b| crate::runtime_db::open(b, &at).unwrap())
                .await
                .unwrap();
        front.settings.open(dir.to_path_buf(), db);
        front.settings.refresh().await;
        let row = |name: &str, value: Value| Override {
            name: name.into(),
            value,
            source: "test".into(),
        };
        let had = vec![
            row("search.rerank", json!(false)),
            row("search.gpus", json!("top:2")),
        ];
        front.settings.set_overrides(None, had).await.unwrap();
        let rows = vec![row("search.gpus", json!("all"))];
        Host::put_settings(&*front, rows).await.unwrap();
        let mut now: Vec<(String, Value)> = front
            .settings
            .global_overrides()
            .into_iter()
            .map(|o| (o.name, o.value))
            .collect();
        now.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            now,
            [
                ("search.gpus".to_owned(), json!("all")),
                ("search.rerank".to_owned(), json!(false))
            ]
        );
    };
    with_front(rig)
}

/// What only the one file of the hub that calls the search may name: the search itself, not its rules or its types.
const THE_SEARCH: [&str; 4] = [
    "muninn::search::Hub",
    "muninn::search::methods",
    "muninn::search::kept",
    "muninn::search::DocEmbedder",
];

/// The lines under DIR that name the search, without the tests' files and the folders that are not compiled.
fn names_the_search(b: &saman::Blocking, dir: &Path, out: &mut Vec<String>) {
    let kept = eitri::fs::read_to_string(b, dir.join("REPLACED.md"));
    if kept.is_ok_and(|note| !note.lines().any(|line| line.starts_with("files:"))) {
        return;
    }
    for entry in eitri::fs::read_dir(b, dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name.contains("tests") {
            continue;
        }
        if eitri::fs::is_dir(b, &path) {
            names_the_search(b, &path, out);
        } else if name.ends_with(".rs") && !path.ends_with("front/index.rs") {
            let text = eitri::fs::read_to_string(b, &path).unwrap();
            let named = text
                .lines()
                .filter(|line| THE_SEARCH.iter().any(|word| line.contains(word)))
                .map(|line| format!("{}: {}", path.display(), line.trim()));
            out.extend(named);
        }
    }
}

/// The hub asks its search in one place, so that the search can be a process of its own.
#[test]
fn one_file_of_the_hub_calls_the_search() {
    let mut named = Vec::new();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    saman::entry(|b| names_the_search(b, &source, &mut named)).unwrap();
    assert!(named.is_empty(), "{named:#?}");
}
