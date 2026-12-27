//! What the search asks of the hub ([`crate::host::Host`]): questions with answers, no more of them than it needs, and none
//! that it answers for itself when the hub cannot.
//!
//! test-pattern: plain (A): the real search with the fake host, which notes what it is asked.

use super::engine::tests::repo;
use super::kit_tests::{Asked, FakeHost, rig, rig_under};
use super::{Hub, w};
use crate::host::{EditorTexts, ProjectIs, Unknown, WhichProject};
use crate::search::project::{Project, ProjectSpec};
use hattr::host::Boxed;
use hrafn::aside::Body;
use norn::deny::SharedDeny;
use runstav::methods::Params;
use runstav::paths;
use serde_json::json;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, Weak};

fn run(f: impl AsyncFnOnce(&saman::Blocking)) {
    saman::entry(|b| saman::Executor::new(2).unwrap().block_on(f(b))).unwrap();
}

/// The calls of the trait NAME in the file AT of this crate that are not a question with an answer of its own: one that is
/// answered without a wait, or one that hands over a handle of what its owner holds.
fn no_questions(b: &saman::Blocking, at: &str, name: &str) -> Vec<String> {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join(at);
    let source = eitri::fs::read_to_string(b, &file).unwrap_or_default();
    let port = source.split(&format!("pub trait {name}: ")).nth(1);
    let port = port.and_then(|rest| rest.split("\n}\n").next());
    let calls: Vec<String> = port
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join(" ")
        .split(';')
        .filter(|call| call.contains("fn "))
        .map(|call| call.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    assert!(
        calls.len() > 8,
        "{name}: its calls are not found: {calls:#?}"
    );
    let handles = ["Handle", "Door", "dyn ", "&mut "];
    calls
        .into_iter()
        .filter(|call| {
            !call.contains("-> Boxed<") || handles.iter().any(|held| call.contains(held))
        })
        .collect()
}

/// The hub and its search can be two processes only when each call between them is a question with an answer of its own.
#[test]
fn each_call_of_the_search_to_the_hub_is_a_question() {
    saman::entry(|b| assert_eq!(no_questions(b, "src/host.rs", "Host"), Vec::<String>::new()))
        .unwrap();
}

#[test]
fn each_call_of_the_hub_to_the_search_is_a_question() {
    saman::entry(|b| {
        assert_eq!(
            no_questions(b, "src/index.rs", "Index"),
            Vec::<String>::new()
        )
    })
    .unwrap();
}

#[test]
fn a_question_about_a_project_asks_once_for_the_providers() {
    run(async |b| {
        let dir = tempfile::tempdir().unwrap();
        let (hub, host, _runtime, _kept) = rig(dir.path()).await;
        let root = repo(b, dir.path());
        for asked in 1..=2 {
            hub.project(&*host, &root).await.unwrap();
            assert_eq!(*saman::lock(&host.asked_providers), asked);
        }
        hub.close_projects().await;
        host.end().await;
    });
}

/// Over a link each round costs its way there and back. Two are enough for a question about a project that is open: what the
/// project is and may show, with the look at the deny-list, then the texts and the servers.
#[test]
fn a_question_asks_the_hub_in_two_rounds_at_most() {
    run(async |b| {
        let dir = tempfile::tempdir().unwrap();
        let hubs = SharedDeny::load(b, &dir.path().join("home"), &dir.path().join("config"));
        let link: Arc<OnceLock<Weak<FakeHost>>> = Arc::default();
        let host = link.clone();
        let deny = SharedDeny::of_hub(Box::new(move |has| {
            let (hubs, host) = (hubs.clone(), host.get().and_then(Weak::upgrade));
            Box::pin(async move {
                let host =
                    host.ok_or_else(|| villa::Error::unavailable("the hub is not there yet"))?;
                // on its way before the others go on, so they and the look are one round
                let _look = Asked::new(&host.rounds);
                host.look_came.send_replace(true);
                let mut question = host.question_came.subscribe();
                annall::done(question.wait_for(|came| *came).await, "a question came");
                hubs.for_process(has).await
            })
        }));
        let (hub, host, _runtime, _kept) = rig_under(dir.path(), deny).await;
        link.set(Arc::downgrade(&host)).unwrap();
        let root = repo(b, dir.path());
        *saman::lock(&host.overlay) = vec![("a.txt".into(), Body::Text(text("one zulu\n")))];
        let mut over = Vec::new();
        for (kind, method, more) in [
            (
                "exact text",
                "search/query",
                json!({"text": "one", "mode": "text"}),
            ),
            ("a symbol", "search/symbols", json!({"name": "one"})),
            ("usages", "search/usages", json!({"name": "one"})),
            (
                "by meaning",
                "search/query",
                json!({"text": "one", "mode": "meaning"}),
            ),
            (
                "a session's, with an overlay",
                "search/query",
                json!({"text": "zulu", "mode": "text", "session": "ext:claude:1-ab"}),
            ),
        ] {
            let mut params = more;
            params["root"] = json!(root);
            let row = runstav::registry::find(method).unwrap();
            // the first one opens the project, and finds the texts for the first time
            for warm in [false, true] {
                let p = (row.decode)(&params).unwrap().0;
                saman::lock(&host.rounds).count = 0;
                host.look_came.send_replace(!warm);
                host.question_came.send_replace(false);
                let answer = super::answer(&hub, &*host, p);
                let answer = stund::within(std::time::Duration::from_secs(30), answer)
                    .await
                    .unwrap_or_else(|_| panic!("{kind}: no look came with the question"));
                let answer =
                    answer.unwrap_or_else(|_| panic!("{kind}: the search does not serve it"));
                assert!(answer.is_ok(), "{kind}: {answer:?}");
                let rounds = saman::lock(&host.rounds).count;
                assert!(rounds > 0, "{kind}: no question is counted");
                if warm && rounds > 2 {
                    over.push(format!("{kind}: {rounds} rounds"));
                }
            }
        }
        assert_eq!(over, Vec::<String>::new());
        hub.close_projects().await;
        host.end().await;
    });
}

/// The paths with a hit of WORD in an exact query, which SESSION asks (none: the user).
async fn hits(
    hub: &Hub,
    host: &FakeHost,
    root: &Path,
    word: &str,
    session: Option<&str>,
) -> Vec<String> {
    let q = json!({"root": root, "text": word, "mode": "text", "scope": "all", "session": session});
    let q: w::QueryParams = serde_json::from_value(q).unwrap();
    let answer = hub.query(host, &q).await.unwrap();
    assert!(answer.complete, "{answer:?}");
    answer.exact.into_iter().map(|h| h.path).collect()
}

/// What went to the search since the last look.
fn sent(host: &FakeHost) -> Vec<String> {
    std::mem::take(&mut *saman::lock(&host.sent))
}

fn text(text: &str) -> Arc<[u8]> {
    Arc::from(text.as_bytes())
}

#[test]
fn a_text_that_is_not_on_disk_goes_to_the_search_once() {
    run(async |b| {
        let dir = tempfile::tempdir().unwrap();
        let (hub, host, _runtime, _kept) = rig(dir.path()).await;
        let root = repo(b, dir.path());
        let types = |typed: &str| {
            *saman::lock(&host.editor) = Ok(EditorTexts {
                texts: vec![("a.txt".into(), text(typed))],
                unplaced: Vec::new(),
                unknown: Vec::new(),
            });
        };
        types("one zulu\n");
        assert_eq!(hits(&hub, &host, &root, "zulu", None).await, ["a.txt"]);
        assert_eq!(sent(&host), ["a.txt"]);
        assert_eq!(hits(&hub, &host, &root, "zulu", None).await, ["a.txt"]);
        assert_eq!(sent(&host), Vec::<String>::new(), "the search has it");

        // the text changes: the next answer is of the new one
        types("one yankee\n");
        assert_eq!(hits(&hub, &host, &root, "yankee", None).await, ["a.txt"]);
        assert_eq!(sent(&host), ["a.txt"]);
        assert!(hits(&hub, &host, &root, "zulu", None).await.is_empty());

        // a session's overlay, beside what the editor holds
        *saman::lock(&host.overlay) = vec![
            ("a.txt".into(), Body::Text(text("one xray\n"))),
            ("gone.txt".into(), Body::Gone),
        ];
        sent(&host);
        let of = Some("s1");
        assert_eq!(hits(&hub, &host, &root, "xray", of).await, ["a.txt"]);
        assert_eq!(sent(&host), ["a.txt"]);
        assert_eq!(hits(&hub, &host, &root, "xray", of).await, ["a.txt"]);
        assert_eq!(sent(&host), Vec::<String>::new());

        // the project ends: nothing of it is kept, neither the session's text of the file nor the editor's
        super::opens::close_all(&hub.projects, None, None).await;
        assert_eq!(hits(&hub, &host, &root, "xray", of).await, ["a.txt"]);
        assert_eq!(
            sent(&host),
            ["a.txt", "a.txt"],
            "a text outlives its project"
        );
        hub.close_projects().await;
        host.end().await;
    });
}

/// A text that is larger than all that the search keeps is searched as every other one, and sent with each answer.
#[test]
fn a_text_larger_than_the_limit_is_searched_and_not_kept() {
    run(async |b| {
        let dir = tempfile::tempdir().unwrap();
        let (hub, host, _runtime, _kept) = rig(dir.path()).await;
        let root = repo(b, dir.path());
        let mut large = "a line of a large text\n".repeat(crate::search::held::KEPT_LIMIT / 23 + 1);
        large.push_str("zulu\n");
        assert!(large.len() > crate::search::held::KEPT_LIMIT);
        *saman::lock(&host.overlay) = vec![("a.txt".into(), Body::Text(text(&large)))];
        for _ in 0..2 {
            let found = hits(&hub, &host, &root, "zulu", Some("s1")).await;
            assert_eq!(found, ["a.txt"]);
            assert_eq!(sent(&host), ["a.txt"]);
        }
        hub.close_projects().await;
        host.end().await;
    });
}

/// Each question about ROOT, whose folder the user keeps out, is answered with no name of a file and no text of one.
async fn shows_nothing(hub: &Arc<Hub>, host: &FakeHost, root: &Path) {
    fn of<T: serde::de::DeserializeOwned>(v: &serde_json::Value) -> T {
        serde_json::from_value(v.clone()).unwrap()
    }
    let word = |mode: &str| json!({"root": root, "text": "quebec", "mode": mode, "scope": "all"});
    let named = json!({"root": root, "name": "quebec"});
    let asked = [
        Params::SearchQuery(of(&word("text"))),
        Params::SearchQuery(of(&word("auto"))),
        Params::SearchSymbols(of(&named)),
        Params::SearchUsages(of(&named)),
        Params::SearchMap(of(&json!({"root": root}))),
        Params::SearchStatus(of(&json!({"root": root}))),
        Params::SearchFiles(of(&json!({"root": root, "query": ""}))),
    ];
    for question in asked {
        let Ok(answer) = super::answer(hub, host, question).await else {
            panic!("a question of the search is not answered");
        };
        let said = match answer {
            Ok(v) => v.to_string(),
            Err(e) => e.message,
        };
        assert!(!said.contains("plain.txt"), "a name: {said}");
        assert!(!said.contains("quebec one"), "a text: {said}");
    }
}

/// The index of a project whose folder the user's list refuses is deleted, but not while nobody knows whether the folder is
/// that project's root: it can be a checkout of a project whose root is allowed. The index that stays answers nothing: no
/// hit, no name of a file and no text.
#[test]
fn an_index_stays_while_the_project_of_its_folder_is_not_known() {
    run(async |b| {
        let dir = tempfile::tempdir().unwrap();
        let (hub, host, _runtime, _kept) = rig(dir.path()).await;
        let root = repo(b, dir.path());
        eitri::fs::write(b, root.join("plain.txt"), "quebec one\n").unwrap();
        assert_eq!(
            hits(&hub, &host, &root, "quebec", None).await,
            ["plain.txt"]
        );
        let id = hub.project(&*host, &root).await.unwrap().id().to_owned();
        let dirs = hub.dirs().unwrap();
        let store = hrafn::CodeStore::path_of(&paths::state_dir(&dirs.env), &id);
        *saman::lock(&host.unknown) = Some("the project table does not answer".into());

        let config = paths::config_dir(&dirs.env);
        eitri::fs::create_dir_all(b, &config).unwrap();
        let file = config.join("personal-notes-deny.json");
        let real = eitri::fs::canonicalize(b, &root).unwrap();
        let list = json!({"version": 1, "entries": [{"kind": "folder", "path": real}]});
        eitri::fs::write(b, &file, list.to_string()).unwrap();
        eitri::fs::set_permissions(b, &file, std::fs::Permissions::from_mode(0o600)).unwrap();
        let home = dir.path().join("home");
        dirs.deny
            .set(Arc::new(norn::deny::DenyList::load(b, &home, &config)));

        hub.delete_refused(&*host).await;
        assert!(
            eitri::fs::present_async(&store).await,
            "the index is deleted on a guess"
        );
        shows_nothing(&hub, &host, &root).await;
        // known again, and the index not deleted yet
        *saman::lock(&host.unknown) = None;
        shows_nothing(&hub, &host, &root).await;
        hub.delete_refused(&*host).await;
        assert!(!eitri::fs::present_async(&store).await, "the index stays");
        hub.close_projects().await;
        host.end().await;
    });
}

/// It knows every folder but one.
struct AllBut {
    door: norn::project::Door,
    folder: PathBuf,
}

impl WhichProject for AllBut {
    fn which_project<'a>(&'a self, folder: &'a Path) -> Boxed<'a, Result<ProjectIs, Unknown>> {
        Box::pin(async move {
            if folder == self.folder {
                return Err(Unknown(villa::Error::conflict("the table is held")));
            }
            self.door.which_project(folder).await
        })
    }
}

/// `search.base` names a checkout, and it is not known now whether it is one of this project. The project does not open on
/// another base, which would build the whole index again; the next question asks again.
#[test]
fn a_project_does_not_open_on_another_base_while_its_own_is_not_known() {
    run(async |b| {
        let dir = tempfile::tempdir().unwrap();
        let (hub, host, _runtime, _kept) = rig(dir.path()).await;
        let root = repo(b, dir.path());
        let base = dir.path().join("base");
        eitri::fs::create_dir_all(b, &base).unwrap();
        let base = eitri::fs::canonicalize(b, &base).unwrap();
        let table = dir.path().join("table");
        eitri::fs::create_dir_all(b, &table).unwrap();
        let dirs = hub.dirs().unwrap();
        let opened = Project::open(ProjectSpec {
            root,
            state: paths::state_dir(&dirs.env),
            caches: dirs.caches.clone(),
            deny: dirs.deny.clone(),
            parsers: dirs.parsers.clone(),
            door: Arc::new(AllBut {
                door: norn::project::Door::in_dir(b, &table),
                folder: base.clone(),
            }),
            config: hrafn::Config::default(),
            embedders: Vec::new(),
            power_root: "/nonexistent".into(),
            base: Some(base),
            #[cfg(feature = "test-hooks")]
            test_permits: None,
            #[cfg(feature = "test-hooks")]
            test_pressure: None,
        })
        .await;
        let why = match opened {
            Ok(project) => {
                let on = project.base_root().to_path_buf();
                project.close().await;
                panic!("it is open on {}", on.display());
            }
            Err(why) => why.to_string(),
        };
        assert!(why.contains("the table is held"), "{why}");
        hub.close_projects().await;
        host.end().await;
    });
}
