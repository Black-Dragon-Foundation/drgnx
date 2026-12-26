//! The search in a process of its own, which has the user's deny-list only from its hub: before the first list, at a change
//! of it, and after the end of the link.
//!
//! test-pattern: plain (A): the real search under a list that the test tells it, as the link does.

use super::super::engine::tests::repo;
use super::super::kit_tests::{FakeHost, env_of, rig, rig_under};
use super::super::{Hub, w};
use super::{deny_status, refuse_denied};
use crate::host::ProjectMove;
use crate::index::{EmbedAsk, EmbedTexts, Here, Index as _, LocalModel, LocalModels};
use crate::search::project::{Project, ProjectSpec};
use crate::search::sources::{ByTheList, Item, Source, SourceKind};
use crate::search::{EMBED_TEXT_VERSION, TEST_TINY};
use hrafn::{KeyKind, QuantRow};
use hrafn_embed::fingerprint::{Identity, builtin_record};
use norn::deny::{DENY_FILE, DenyList, SharedDeny};
use runstav::paths;
use runstav::wire::{Error, ErrorCode};
use serde_json::json;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use urdr::graph::search::{BoxFuture, EmbedError};

/// What the steps that no question waits for may take before the row fails.
const LIMIT: Duration = Duration::from_secs(30);

fn run(f: impl AsyncFnOnce(&saman::Blocking)) {
    saman::entry(|b| saman::Executor::new(2).unwrap().block_on(f(b))).unwrap();
}

/// The list of a user whose deny file has FILE in it.
fn list(b: &saman::Blocking, dir: &Path, file: &str) -> DenyList {
    let (home, config) = (dir.join("home"), dir.join("config"));
    for folder in [&home, &config] {
        eitri::fs::create_dir_all(b, folder).unwrap();
    }
    eitri::fs::write(b, config.join(DENY_FILE), file).unwrap();
    DenyList::load(b, &home, &config)
}

/// A deny file with the one file AT in it.
fn denies(at: &Path) -> String {
    json!({"version": 1, "entries": [{"kind": "file", "path": at}]}).to_string()
}

/// The paths with a hit of WORD.
async fn hits(search: &Here, root: &Path, word: &str) -> Result<Vec<String>, Error> {
    let q = json!({"root": root, "text": word, "mode": "text", "scope": "all"});
    let q: w::QueryParams = serde_json::from_value(q).unwrap();
    let answer = search.query(q).await?;
    Ok(answer.exact.into_iter().map(|h| h.path).collect())
}

/// Each kind of question to the search is refused because it has no list.
async fn answers_nothing(search: &Here, root: &Path) {
    let q = hits(search, root, "proj").await.unwrap_err();
    assert_eq!(q.code, ErrorCode::Unavailable, "{q:?}");
    let open = search.open(root).await.unwrap_err();
    assert_eq!(open.code, ErrorCode::Unavailable, "{open:?}");
    assert_eq!(search.local_models().await, LocalModels::default());
    let ask = EmbedAsk {
        by: LocalModel::Builtin,
        model: "any".into(),
        caller: "test".into(),
        texts: EmbedTexts::Docs(vec!["a text".into()]),
    };
    let refused = search.embed(ask).await.unwrap_err();
    assert_eq!(refused.0, "the model cannot embed now");
}

/// How often the host opened a project.
fn opens(host: &FakeHost) -> usize {
    let moves = saman::lock(&host.moves);
    let opens = moves
        .iter()
        .filter(|m| matches!(m, ProjectMove::Opens { .. }));
    opens.count()
}

async fn followed(hub: &Hub, deny: &SharedDeny) {
    let generation = *deny.changes().borrow();
    stund::real::timeout(LIMIT, hub.deny_followed(generation))
        .await
        .expect("the projects follow the list");
}

#[test]
fn nothing_is_answered_before_the_first_list() {
    run(async |b| {
        let dir = tempfile::tempdir().unwrap();
        let root = repo(b, dir.path());
        let told = SharedDeny::new(list(b, dir.path(), &denies(&root.join("a.txt"))));
        let deny = SharedDeny::not_told();
        let (hub, host, _runtime, _kept) = rig_under(dir.path(), deny.clone()).await;
        let search = Here(hub.clone());

        answers_nothing(&search, &root).await;
        assert_eq!(opens(&host), 0, "no project is opened to find that out");
        assert_eq!(deny_status(&deny), None, "it has nothing to say of a list");

        deny.told(told.crossing()).unwrap();
        search.open(&root).await.unwrap();
        // the file's text is the name of its folder
        let word = dir.path().file_name().unwrap().to_str().unwrap();
        let found = hits(&search, &root, word).await.unwrap();
        assert_eq!(found, Vec::<String>::new(), "the first list denies it");
        hub.close_projects().await;
        host.end().await;
    });
}

#[test]
fn the_end_of_the_link_stops_each_answer_and_the_vector_server() {
    run(async |b| {
        let dir = tempfile::tempdir().unwrap();
        let (hub, host, _runtime, _kept) = rig(dir.path()).await;
        let root = repo(b, dir.path());
        let search = Here(hub.clone());
        search.open(&root).await.unwrap();
        let serve = || w::ServeStartParams {
            listen: "127.0.0.1:0".into(),
            plain: Some(true),
            no_embed: Some(true),
        };
        hub.serve_start(&*host, serve()).await.unwrap();

        hub.link_ended();
        assert!(!hub.serve_end(), "the vector server had ended");
        answers_nothing(&search, &root).await;

        // one that was on its way when the link ended
        let late = hub.serve_start(&*host, serve()).await.unwrap_err();
        assert_eq!(late.code, ErrorCode::Unavailable, "{late:?}");
        assert!(!hub.serve_end(), "no server stays behind");
        hub.close_projects().await;
        host.end().await;
    });
}

/// A pass that lists the files after the end of the link holds to the list of before. One under a list that denies all would
/// take each row out, and every restart of the hub would build the index again.
#[test]
fn a_pass_after_the_end_of_the_link_takes_no_row_out() {
    run(async |b| {
        let dir = tempfile::tempdir().unwrap();
        let root = repo(b, dir.path());
        for (name, text) in [("kept.rs", "one"), ("denied.rs", "two")] {
            eitri::fs::write(b, root.join(name), format!("pub fn {text}() {{}}\n")).unwrap();
        }
        let denied = denies(&root.join("denied.rs"));
        let deny = SharedDeny::new(list(b, dir.path(), &denied));
        let (hub, host, _runtime, _kept) = rig_under(dir.path(), deny).await;
        // the project alone: the search closes its own ones at the end of the link, and then there is no store to read
        let dirs = hub.dirs().unwrap();
        let project = Project::open(ProjectSpec {
            root: root.clone(),
            state: paths::state_dir(&dirs.env),
            caches: dirs.caches.clone(),
            deny: dirs.deny.clone(),
            parsers: dirs.parsers.clone(),
            door: host.clone(),
            config: hrafn::Config::default(),
            embedders: Vec::new(),
            power_root: "/nonexistent".into(),
            base: None,
            #[cfg(feature = "test-hooks")]
            test_permits: None,
            #[cfg(feature = "test-hooks")]
            test_pressure: None,
        })
        .await
        .unwrap();
        let rows = async || {
            let read = project.store().handle().read(|c| {
                let mut st =
                    c.prepare("select path from file where blob is not null order by path")?;
                let paths = st
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(paths)
            });
            read.await.unwrap()
        };
        project.refresh_now().await.unwrap();
        assert_eq!(rows().await, ["a.txt", "kept.rs"]);

        eitri::fs::write(b, root.join("kept.rs"), "pub fn three() {}\n").unwrap();
        hub.link_ended();
        project.refresh_now().await.unwrap();
        assert_eq!(rows().await, ["a.txt", "kept.rs"]);
        project.close().await;
        hub.close_projects().await;
        host.end().await;
    });
}

/// The user who denied a file has an answer only when the file is out of the open project, and one who broke the file only
/// when every project has ended.
#[test]
fn who_changed_the_list_can_wait_until_the_projects_follow_it() {
    run(async |b| {
        let dir = tempfile::tempdir().unwrap();
        let root = repo(b, dir.path());
        let deny = SharedDeny::new(list(b, dir.path(), &denies(&dir.path().join("other"))));
        let (hub, host, _runtime, _kept) = rig_under(dir.path(), deny.clone()).await;
        let search = Here(hub.clone());
        search.open(&root).await.unwrap();
        assert_eq!(opens(&host), 1);

        deny.set(Arc::new(list(b, dir.path(), &denies(&root.join("a.txt")))));
        followed(&hub, &deny).await;
        assert_eq!(opens(&host), 2, "it is open under the new list");

        deny.set(Arc::new(list(b, dir.path(), "{")));
        followed(&hub, &deny).await;
        let last = saman::lock(&host.moves).pop();
        assert!(matches!(last, Some(ProjectMove::Closed { .. })), "{last:?}");
        hub.close_projects().await;
        host.end().await;
    });
}

/// A provider that counts what it is asked.
struct Counts {
    ident: Identity,
    lookups: AtomicUsize,
    texts: Mutex<Vec<String>>,
}

impl Source for Counts {
    fn id(&self) -> &str {
        "counts"
    }
    fn kind(&self) -> SourceKind {
        SourceKind::Embed
    }
    fn identity(&self) -> Option<Identity> {
        Some(self.ident.clone())
    }
    fn may_send_text(&self) -> bool {
        true
    }
    fn max_batch(&self) -> usize {
        8
    }
    fn lookup<'a>(
        &'a self,
        _kind: KeyKind,
        keys: &'a [[u8; 32]],
    ) -> BoxFuture<'a, Result<Vec<Option<QuantRow>>, EmbedError>> {
        self.lookups.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move { Ok(vec![None; keys.len()]) })
    }
    fn embed<'a>(
        &'a self,
        items: &'a [Item],
        _overriding: bool,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        saman::lock(&self.texts).extend(items.iter().map(|(_, _, t)| t.clone()));
        Box::pin(async move { Ok(vec![vec![0.5]; items.len()]) })
    }
    fn probe(&self) -> BoxFuture<'_, Result<Identity, EmbedError>> {
        Box::pin(async { Ok(self.ident.clone()) })
    }
}

#[test]
fn a_provider_is_asked_only_while_the_list_is_known() {
    run(async |b| {
        let dir = tempfile::tempdir().unwrap();
        let hubs = SharedDeny::new(list(b, dir.path(), &denies(&dir.path().join("other"))));
        let deny = SharedDeny::not_told();
        let provider = Arc::new(Counts {
            ident: Identity::new(builtin_record(&TEST_TINY, EMBED_TEXT_VERSION), "counts"),
            lookups: AtomicUsize::new(0),
            texts: Mutex::default(),
        });
        let source = ByTheList::new(provider.clone(), deny.clone());
        // which of the two asks were answered now, and what the provider has got so far
        let asked = async |text: &str| {
            let item = (KeyKind::Chunk, [0; 32], text.to_owned());
            let embedded = source.embed(&[item], true).await.is_ok();
            let found = source.lookup(KeyKind::Chunk, &[[0; 32]]).await.is_ok();
            let lookups = provider.lookups.load(Ordering::SeqCst);
            let texts = saman::lock(&provider.texts).clone();
            (embedded, found, lookups, texts)
        };
        let known = vec!["known".to_owned()];

        assert_eq!(asked("before").await, (false, false, 0, Vec::new()));
        deny.told(hubs.crossing()).unwrap();
        assert_eq!(asked("known").await, (true, true, 1, known.clone()));
        hubs.set(Arc::new(list(b, dir.path(), "{")));
        deny.told(hubs.crossing()).unwrap();
        assert_eq!(asked("broken").await, (false, false, 1, known.clone()));
        deny.over();
        assert_eq!(asked("after").await, (false, false, 1, known));
    });
}

/// Pattern D. The user saves the deny file and nothing tells the hub: the next question of each kind has the list of that
/// save, and so has the next text on its way to a provider.
#[test]
fn a_save_of_the_deny_file_is_in_force_at_the_next_question() {
    run(async |b| {
        let dir = tempfile::tempdir().unwrap();
        let (hub, host, _runtime, _kept) = rig(dir.path()).await;
        let root = repo(b, dir.path());
        let search = Here(hub.clone());
        let word = dir.path().file_name().unwrap().to_str().unwrap();
        assert_eq!(hits(&search, &root, word).await.unwrap(), ["a.txt"]);
        let config = paths::config_dir(&env_of(dir.path()));
        eitri::fs::create_dir_all(b, &config).unwrap();
        let save = |text: &str| {
            eitri::replace_file(b, &config.join(DENY_FILE), text.as_bytes()).unwrap();
        };
        let deny = hub.dirs().unwrap().deny.clone();
        let at = root.join("a.txt");

        save(&denies(&at));
        assert_eq!(hits(&search, &root, word).await.unwrap(), [""; 0]);
        let e = refuse_denied(&deny, at.clone(), "path").await.unwrap_err();
        assert_eq!(e.code, ErrorCode::NotAllowed, "{e:?}");
        save(&denies(&root.join("other.txt")));
        assert_eq!(refuse_denied(&deny, at.clone(), "path").await, Ok(None));
        assert_eq!(hits(&search, &root, word).await.unwrap(), ["a.txt"]);

        let provider = Arc::new(Counts {
            ident: Identity::new(builtin_record(&TEST_TINY, EMBED_TEXT_VERSION), "counts"),
            lookups: AtomicUsize::new(0),
            texts: Mutex::default(),
        });
        let source = ByTheList::new(provider.clone(), deny.clone());
        let item = (KeyKind::Chunk, [0; 32], "a text".to_owned());
        save("{");
        assert!(source.embed(&[item], true).await.is_err());
        assert!(saman::lock(&provider.texts).is_empty());
        let e = hits(&search, &root, word).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::NotAllowed, "{e:?}");
        hub.close_projects().await;
        host.end().await;
    });
}
