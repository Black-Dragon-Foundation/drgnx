//! The search in a process of its own, which has the user's deny-list only from its hub: before the first list, at a change
//! of it, and after the end of the link.
//!
//! test-pattern: plain (A): the real search under a list that the test tells it, as the link does.

use super::super::engine::tests::repo;
use super::super::kit_tests::{FakeHost, env_of, rig, rig_under};
use super::super::{Hub, w};
use super::{deny_status, refuse_private};
use crate::host::ProjectMove;
use crate::index::{EmbedAsk, EmbedTexts, Here, Index as _, LocalModel, LocalModels, judged_at};
use crate::search::caches::Caches;
use crate::search::project::{Project, ProjectSpec};
use crate::search::send::Gate;
use crate::search::sources::{FillOutcome, Item, Sends, Source, SourceChain, SourceKind};
use crate::search::{EMBED_TEXT_VERSION, TEST_TINY};
use hrafn::{KeyKind, QuantRow, VectorCache};
use hrafn_embed::fingerprint::{Identity, builtin_record};
use norn::deny::{DENY_FILE, DenyList, SharedDeny, Step};
use runstav::paths;
use runstav::wire::{Error, ErrorCode};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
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
        texts: EmbedTexts::Records {
            texts: vec!["a text".into()],
            generation: 1,
        },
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
    texts: Mutex<Vec<String>>,
}

impl Counts {
    fn new() -> Arc<Counts> {
        Arc::new(Counts {
            ident: Identity::new(builtin_record(&TEST_TINY, EMBED_TEXT_VERSION), "counts"),
            texts: Mutex::default(),
        })
    }

    /// The chain with this provider alone, of a project whose rows hold to the list that DENY has now.
    fn chain(self: &Arc<Self>, deny: &SharedDeny) -> SourceChain {
        let sends = Arc::new(Sends::new(deny.clone(), deny.held().now()));
        SourceChain::new(self.ident.fp, vec![self.clone() as Arc<dyn Source>], sends)
    }

    /// The cache of its vectors, in the state folder DIR.
    async fn cache(&self, dir: &Path) -> Arc<VectorCache> {
        self.cache_in(&Caches::new(dir)).await
    }

    async fn cache_in(&self, caches: &Arc<Caches>) -> Arc<VectorCache> {
        caches.get(&self.ident).await.unwrap()
    }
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
        _gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Option<QuantRow>>, EmbedError>> {
        Box::pin(async move { Ok(vec![None; keys.len()]) })
    }
    fn embed<'a>(
        &'a self,
        items: &'a [Item],
        _overriding: bool,
        gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(async move {
            let _permit = gate.may().await.map_err(|held| EmbedError(held.0))?;
            saman::lock(&self.texts).extend(items.iter().map(|(_, _, t)| t.clone()));
            Ok(vec![vec![0.5; TEST_TINY.dims]; items.len()])
        })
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
        deny.told(hubs.crossing()).unwrap();
        let provider = Counts::new();
        let mut chain = provider.chain(&deny);
        let cache = provider.cache(dir.path()).await;
        // whether the ask was answered, and what the provider has got so far
        let mut asked = async |key: u8, text: &str| {
            let item = (KeyKind::Chunk, [key; 32], text.to_owned());
            let out = chain.fill(&cache, &[item], crate::clock::now()).await;
            let texts = saman::lock(&provider.texts).clone();
            (matches!(out, FillOutcome::Filled { .. }), texts)
        };
        let known = vec!["known".to_owned()];

        assert_eq!(asked(0, "known").await, (true, known.clone()));
        hubs.set(Arc::new(list(b, dir.path(), "{")));
        deny.told(hubs.crossing()).unwrap();
        assert_eq!(asked(1, "broken").await, (false, known.clone()));
        deny.over();
        assert_eq!(asked(2, "after").await, (false, known));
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
        let e = refuse_private(&deny, at.clone(), "path").await.unwrap_err();
        assert_eq!(e.code, ErrorCode::NotAllowed, "{e:?}");
        save(&denies(&root.join("other.txt")));
        assert_eq!(refuse_private(&deny, at.clone(), "path").await, Ok(None));
        assert_eq!(hits(&search, &root, word).await.unwrap(), ["a.txt"]);

        let provider = Counts::new();
        let mut chain = provider.chain(&deny);
        let cache = provider.cache(dir.path()).await;
        let item = (KeyKind::Chunk, [0; 32], "a text".to_owned());
        save("{");
        let out = chain.fill(&cache, &[item], crate::clock::now()).await;
        assert_eq!(out, FillOutcome::ListMoved);
        assert!(saman::lock(&provider.texts).is_empty());
        let e = hits(&search, &root, word).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::NotAllowed, "{e:?}");
        hub.close_projects().await;
        host.end().await;
    });
}

/// Pattern D. The list moves, and the disk gives no answer as an open project is to follow it: nobody can say what the new
/// list takes out of it, so it ends. It opens again when there is an answer, with no question and no other change.
#[test]
fn a_project_that_cannot_follow_the_list_ends_until_there_is_an_answer() {
    run(async |b| {
        let dir = tempfile::tempdir().unwrap();
        let (hub, host, _runtime, _kept) = rig(dir.path()).await;
        let root = repo(b, dir.path());
        Here(hub.clone()).open(&root).await.unwrap();
        assert_eq!(opens(&host), 1);
        let deny = hub.dirs().unwrap().deny.clone();
        let (loaded, heals) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        let (after, healed) = (loaded.clone(), heals.clone());
        deny.at_each_step(move |_, step| match step {
            Step::Loaded => after.store(true, Ordering::SeqCst),
            _ => assert!(
                !after.load(Ordering::SeqCst) || healed.load(Ordering::SeqCst),
                "the disk gives nothing"
            ),
        });
        let config = paths::config_dir(&env_of(dir.path()));
        eitri::fs::create_dir_all(b, &config).unwrap();
        let entry = denies(&root.join("other.txt"));
        eitri::replace_file(b, &config.join(DENY_FILE), entry.as_bytes()).unwrap();
        deny.look().await;
        assert!(loaded.load(Ordering::SeqCst), "the save was seen");
        followed(&hub, &deny).await;
        let last = saman::lock(&host.moves).last().cloned();
        assert!(matches!(last, Some(ProjectMove::Closed { .. })), "{last:?}");

        let mut moved = host.moved.subscribe();
        heals.store(true, Ordering::SeqCst);
        assert!(deny.look().await.failed().is_none());
        let opened = async {
            while opens(&host) < 2 {
                moved.changed().await.unwrap();
            }
        };
        stund::real::timeout(LIMIT, opened).await.expect("it opens");
        hub.close_projects().await;
        host.end().await;
    });
}

/// Pattern D. The user saves the deny file after a pack was written and before the export has its answer: the pack does not
/// stay. A list with a problem ends the export with an error; under another list the export runs again, and its one pack has
/// no vector of the file that the list denies. A caller that goes away leaves no pack either.
#[test]
fn a_pack_stays_only_under_the_list_that_it_was_written_under() {
    #[derive(Clone, Copy, Debug)]
    enum Case {
        Broken,
        Denies,
        Gone,
    }
    for case in [Case::Broken, Case::Denies, Case::Gone] {
        run(async |b| {
            let dir = tempfile::tempdir().unwrap();
            let (hub, host, _runtime, _kept) = rig(dir.path()).await;
            let root = repo(b, dir.path());
            eitri::fs::write(b, root.join("b.txt"), "another text\n").unwrap();
            let config = paths::config_dir(&env_of(dir.path()));
            eitri::fs::create_dir_all(b, &config).unwrap();
            let project = hub.project(&*host, &root).await.unwrap();
            project.refresh_now().await.unwrap();
            let cache = Counts::new().cache_in(project.caches()).await;
            for (kind, key, _) in hrafn::missing(project.store(), &cache, 100).await.unwrap() {
                let row = (key, vec![0.5; TEST_TINY.dims]);
                let dims = TEST_TINY.dims as u32;
                cache.put(kind, dims, &[row]).await.unwrap();
            }
            drop(project);
            let folder = root.join(".drgnx/packs");
            let packs = {
                let folder = folder.clone();
                move |b: &saman::Blocking| -> Vec<PathBuf> {
                    let Ok(entries) = eitri::fs::read_dir(b, &folder) else {
                        return Vec::new();
                    };
                    entries.map(|e| e.unwrap().path()).collect()
                }
            };
            let export = async || {
                let row = runstav::registry::find("search/export").unwrap();
                let p = (row.decode)(&json!({"root": root})).unwrap().0;
                let answer = super::super::answer(&hub, &*host, p).await;
                answer.unwrap_or_else(|_| panic!("the search serves an export"))
            };
            let all = export().await.unwrap();
            let [first] = packs(b).try_into().expect("one pack");
            eitri::fs::remove_file(b, &first).unwrap();

            let (came, comes) = tokio::sync::oneshot::channel();
            let came = Mutex::new(Some(came));
            let (go, goes) = std::sync::mpsc::channel::<()>();
            let goes = Mutex::new(goes);
            let text = match case {
                Case::Denies => denies(&root.join("a.txt")),
                Case::Broken | Case::Gone => "{".to_owned(),
            };
            let (at, written) = (config.join(DENY_FILE), packs.clone());
            let deny = hub.dirs().unwrap().deny.clone();
            // the look after the pack was written is the first one that finds a pack
            deny.at_each_step(move |b, step| {
                if step != Step::Stamps || written(b).is_empty() {
                    return;
                }
                let Some(came) = saman::lock(&came).take() else {
                    return;
                };
                eitri::replace_file(b, &at, text.as_bytes()).unwrap();
                annall::done(came.send(()), "the export looks again");
                if matches!(case, Case::Gone) {
                    saman::recv_timeout(b, &saman::lock(&goes), LIMIT).unwrap();
                }
            });
            match case {
                Case::Broken => {
                    let e = export().await.unwrap_err();
                    assert_eq!(e.code, ErrorCode::NotAllowed, "{e:?}");
                    assert_eq!(packs(b), Vec::<PathBuf>::new());
                }
                Case::Denies => {
                    let one = export().await.unwrap();
                    let path = PathBuf::from(one["path"].as_str().unwrap());
                    assert_eq!(packs(b), [path]);
                    let keys = |a: &serde_json::Value| a["keys"].as_u64().unwrap();
                    assert!(keys(&one) < keys(&all), "{one} {all}");
                }
                Case::Gone => {
                    tokio::select! {
                        answer = export() => panic!("{answer:?}"),
                        looks = comes => looks.unwrap(),
                    }
                    go.send(()).unwrap();
                    let gone = async || packs(b).is_empty().then_some(());
                    skuld::wait_until_async("the pack goes", LIMIT.as_secs(), gone).await;
                }
            }
            hub.close_projects().await;
            host.end().await;
        });
    }
}

/// A user names a file of theirs as the target of an export that fails: the file stays as it was.
#[test]
fn an_export_that_fails_leaves_the_file_at_its_target_as_it_was() {
    run(async |b| {
        let dir = tempfile::tempdir().unwrap();
        let (hub, host, _runtime, _kept) = rig(dir.path()).await;
        let root = repo(b, dir.path());
        let config = paths::config_dir(&env_of(dir.path()));
        eitri::fs::create_dir_all(b, &config).unwrap();
        let project = hub.project(&*host, &root).await.unwrap();
        project.refresh_now().await.unwrap();
        let cache = Counts::new().cache_in(project.caches()).await;
        for (kind, key, _) in hrafn::missing(project.store(), &cache, 100).await.unwrap() {
            let row = (key, vec![0.5; TEST_TINY.dims]);
            let dims = TEST_TINY.dims as u32;
            cache.put(kind, dims, &[row]).await.unwrap();
        }
        drop(project);
        let folder = dir.path().join("mine");
        eitri::fs::create_dir_all(b, &folder).unwrap();
        let out = folder.join("out.vpack");
        eitri::fs::write(b, &out, "mine").unwrap();
        let (at, target, beside) = (config.join(DENY_FILE), out.clone(), folder.clone());
        let deny = hub.dirs().unwrap().deny.clone();
        // the list breaks at the first look that finds the export at work on the disk
        deny.at_each_step(move |b, step| {
            let untouched = eitri::fs::read_to_string(b, &target).is_ok_and(|t| t == "mine");
            let alone = eitri::fs::read_dir(b, &beside).is_ok_and(|d| d.count() == 1);
            if step != Step::Stamps || (untouched && alone) || eitri::fs::present(b, &at) {
                return;
            }
            eitri::replace_file(b, &at, b"{").unwrap();
        });
        let row = runstav::registry::find("search/export").unwrap();
        let p = (row.decode)(&json!({"root": root, "out": out})).unwrap().0;
        let answer = super::super::answer(&hub, &*host, p).await;
        let e = answer
            .unwrap_or_else(|_| panic!("the search serves an export"))
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::NotAllowed, "{e:?}");
        assert_eq!(eitri::fs::read_to_string(b, &out).unwrap(), "mine");
        assert_eq!(eitri::fs::read_dir(b, &folder).unwrap().count(), 1);
        hub.close_projects().await;
        host.end().await;
    });
}

/// Records that the hub judged under one list do not go out in this process under another.
#[test]
fn records_judged_under_another_list_are_refused() {
    run(async |b| {
        let dir = tempfile::tempdir().unwrap();
        let deny = SharedDeny::empty();
        let generation = *deny.changes().borrow();
        let judged = judged_at(Some(deny.clone()), generation).await;
        assert!(judged.is_ok(), "{judged:?}");

        let other = list(b, dir.path(), &denies(&dir.path().join("a.txt")));
        deny.set(Arc::new(other));
        let judged = judged_at(Some(deny), generation).await;
        assert!(judged.is_err(), "{judged:?}");
    })
}
