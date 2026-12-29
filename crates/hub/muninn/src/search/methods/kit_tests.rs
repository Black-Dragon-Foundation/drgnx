//! The hub's side of the search service, for the tests of the service: real settings, a real project table and a real
//! runtime database. What the service broadcasts is kept, and there is no gateway: no server, no vector provider.

use super::Hub;
pub(crate) use super::engine::tests::repo;
use crate::host::texts::{EditorHeld, HeldBody, HeldText, TextHash, told};
use crate::host::{
    Anchored, EditorTexts, Host, ProjectIs, ProjectMove, Providers, Unknown, WhichProject,
};
use hattr::host::{Boxed, Reader};
use hattr::overrides::Override;
use hattr::reads::Reads;
use hrafn::aside::Body;
use norn::write::memory::anchors::Verdict;
use runstav::methods::search::ChainEntry;
use runstav::paths::{self, Env};
use runstav::wire::Error;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub(crate) struct FakeHost {
    pub settings: Arc<hattr::Settings>,
    bus: straumr::Bus,
    door: norn::project::Door,
    /// Each broadcast, in order: its event and its data.
    pub said: Mutex<Vec<(String, Value)>>,
    /// What the user's editor holds and has not saved, or why nobody can say it.
    pub editor: Mutex<Result<crate::host::EditorTexts, String>>,
    /// What the overlay of each session holds.
    pub overlay: Mutex<hrafn::aside::Overlaid>,
    /// The one checkout that `editor` and `overlay` are about (none: each one).
    pub held_in: Mutex<Option<PathBuf>>,
    /// The records' folder and the anchored files; none when no mirror gives that folder.
    pub anchors: Mutex<Option<Anchored>>,
    /// Each verdict that a look handed on, in order.
    pub settled: Mutex<Vec<Verdict>>,
    /// Each step of a project that the search told, in order.
    pub moves: Mutex<Vec<ProjectMove>>,
    /// Sent after each step.
    pub moved: tokio::sync::watch::Sender<()>,
    /// The newest opening.
    epoch: Mutex<u64>,
    /// Why the hub opens no project (none: it opens each).
    pub refuses: Mutex<Option<String>>,
    /// Why it is not known which project a folder is in (none: it is known).
    pub unknown: Mutex<Option<String>>,
    /// How often the search asked for the providers.
    pub asked_providers: Mutex<usize>,
    /// The path of each text that went to the search, in order.
    pub sent: Mutex<Vec<String>>,
    /// The rounds that the search made to the host.
    pub rounds: Mutex<Rounds>,
    /// Whether the look at the deny-list came; each question on its way waits for it. Another task sends the look, so a
    /// test that counts the rounds sets the order here.
    pub look_came: tokio::sync::watch::Sender<bool>,
    /// Whether a question came since a test set this to false. The look can end before the question is on its way, so a test
    /// that counts the rounds lets the look wait for it.
    pub question_came: tokio::sync::watch::Sender<bool>,
    /// How long the answer about a sandboxed job takes, on the test's clock.
    pub touched_after: Mutex<std::time::Duration>,
    /// The owner of the settings' turns.
    tree: saman::tree::Tree,
}

/// The questions to the host, counted as a link would take them: those that are on their way at the same time are one round.
#[derive(Default)]
pub(crate) struct Rounds {
    on_their_way: usize,
    pub count: usize,
}

/// One question on its way.
pub(crate) struct Asked<'a>(&'a Mutex<Rounds>);

impl<'a> Asked<'a> {
    pub fn new(rounds: &'a Mutex<Rounds>) -> Asked<'a> {
        let mut now = saman::lock(rounds);
        now.count += usize::from(now.on_their_way == 0);
        now.on_their_way += 1;
        Asked(rounds)
    }
}

impl Drop for Asked<'_> {
    fn drop(&mut self) {
        saman::lock(self.0).on_their_way -= 1;
    }
}

impl FakeHost {
    /// ANSWER as the answer to one question. It takes a few turns, so the questions that go out together overlap.
    pub fn round<'a, T: Send + 'a>(
        &'a self,
        answer: impl Future<Output = T> + Send + 'a,
    ) -> Boxed<'a, T> {
        Box::pin(async move {
            let _asked = Asked::new(&self.rounds);
            self.question_came.send_replace(true);
            let mut look = self.look_came.subscribe();
            annall::done(look.wait_for(|came| *came).await, "the look came");
            for _ in 0..8 {
                tokio::task::yield_now().await;
            }
            answer.await
        })
    }

    /// Ends what the host owns.
    pub async fn end(&self) {
        self.tree.stop(&saman::Cancel::new()).await;
    }

    /// Whether `editor` and `overlay` are about the checkout at ROOT.
    fn holds_in(&self, root: &Path) -> bool {
        saman::lock(&self.held_in)
            .as_deref()
            .is_none_or(|at| at == root)
    }

    /// What the overlay of each session holds in the checkout at ROOT.
    fn overlay_in(&self, root: &Path) -> hrafn::aside::Overlaid {
        if self.holds_in(root) {
            saman::lock(&self.overlay).clone()
        } else {
            Vec::new()
        }
    }

    /// ANSWER, with the path of each text that goes out with it noted.
    fn sends(&self, answer: Vec<HeldText>) -> Vec<HeldText> {
        let out = answer.iter().filter_map(|t| match t.body {
            HeldBody::Text(..) => Some(t.path.clone()),
            HeldBody::Gone | HeldBody::Known(_) => None,
        });
        saman::lock(&self.sent).extend(out);
        answer
    }
}

impl Reader for FakeHost {
    fn reads(&self) -> Arc<dyn Reads> {
        self.settings.clone()
    }
    fn bus(&self) -> &straumr::Bus {
        &self.bus
    }
    fn broadcast(&self, event: &str, data: Value) {
        saman::lock(&self.said).push((event.to_owned(), data));
    }
}

impl WhichProject for FakeHost {
    fn which_project<'a>(&'a self, folder: &'a Path) -> Boxed<'a, Result<ProjectIs, Unknown>> {
        self.round(async move {
            if let Some(why) = saman::lock(&self.unknown).clone() {
                return Err(Unknown(villa::Error::conflict(why)));
            }
            self.door.which_project(folder).await
        })
    }
}

impl Host for FakeHost {
    /// One project: its epoch is the count of its openings.
    fn project_moved(
        &self,
        _id: &str,
        m: ProjectMove,
    ) -> Boxed<'static, Result<Option<u64>, String>> {
        let opens = matches!(
            m,
            ProjectMove::Opens { .. } | ProjectMove::OpensUnasked { .. }
        );
        if opens && let Some(why) = saman::lock(&self.refuses).clone() {
            return Box::pin(async { Err(why) });
        }
        saman::lock(&self.moves).push(m);
        let now = {
            let mut epoch = saman::lock(&self.epoch);
            *epoch += u64::from(opens);
            *epoch
        };
        self.moved.send_replace(());
        Box::pin(async move { Ok((now > 0).then_some(now)) })
    }
    fn settings_of<'a>(&'a self, at: &'a Path) -> Boxed<'a, villa::Result<Vec<String>>> {
        self.round(async move {
            self.settings
                .files_read(self.door.identify(at).await?)
                .await
        })
    }
    fn is_touched<'a>(&'a self, _root: &'a Path) -> Boxed<'a, bool> {
        let took = *saman::lock(&self.touched_after);
        self.round(async move {
            if !took.is_zero() {
                crate::clock::advance(took).await;
            }
            false
        })
    }
    fn commit_links(
        &self,
        _shas: Vec<String>,
    ) -> Boxed<'_, HashMap<String, crate::search::history::graph::CommitLinks>> {
        Box::pin(async { HashMap::new() })
    }
    fn providers(&self, _chain: Vec<hattr::providers::ChainStep>) -> Boxed<'_, Providers> {
        *saman::lock(&self.asked_providers) += 1;
        self.round(async {
            Providers {
                embedders: Ok(Vec::new()),
                vectors: Vec::new(),
                vectors_stamp: Vec::new(),
            }
        })
    }
    /// Nothing is spent here.
    fn spent<'a>(&'a self, _job: &'a str) -> Boxed<'a, Result<f64, String>> {
        Box::pin(async { Ok(0.0) })
    }
    fn record_spend(&self, _row: bifrost::engine::SpendRow) -> Boxed<'_, ()> {
        Box::pin(async {})
    }
    fn put_settings(&self, _rows: Vec<Override>) -> Boxed<'_, Result<(), Error>> {
        Box::pin(async { Ok(()) })
    }
    fn overlay_texts<'a>(
        &'a self,
        _session: &'a str,
        root: &'a Path,
        known: Vec<TextHash>,
    ) -> Boxed<'a, villa::Result<Vec<HeldText>>> {
        let told = self.sends(told(self.overlay_in(root), &known));
        self.round(async move { Ok(told) })
    }
    fn overlay_paths<'a>(
        &'a self,
        _session: &'a str,
        root: &'a Path,
    ) -> Boxed<'a, villa::Result<Vec<String>>> {
        let held = self.overlay_in(root);
        Box::pin(async move { Ok(held.into_iter().map(|(path, _)| path).collect()) })
    }
    fn unsaved_texts<'a>(
        &'a self,
        root: &'a Path,
        known: Vec<TextHash>,
    ) -> Boxed<'a, villa::Result<EditorHeld>> {
        let said = if self.holds_in(root) {
            saman::lock(&self.editor).clone()
        } else {
            Ok(EditorTexts::default())
        };
        let said = said.map(
            |EditorTexts {
                 texts,
                 unplaced,
                 unknown,
             }| {
                let texts = texts.into_iter().map(|(p, t)| (p, Body::Text(t)));
                EditorHeld {
                    texts: self.sends(told(texts.collect(), &known)),
                    unplaced,
                    unknown,
                }
            },
        );
        self.round(async move { said.map_err(villa::Error::invalid) })
    }
    fn file_anchors(&self) -> Boxed<'_, villa::Result<Option<Anchored>>> {
        let held = saman::lock(&self.anchors).clone();
        Box::pin(async move { Ok(held) })
    }
    fn settle_anchors(&self, verdicts: Vec<Verdict>) -> Boxed<'_, villa::Result<()>> {
        saman::lock(&self.settled).extend(verdicts);
        Box::pin(async { Ok(()) })
    }
    /// It embeds no entities.
    fn chain_moved(&self, _retry: bool) -> Boxed<'_, ()> {
        Box::pin(async {})
    }
    fn chain_entries(&self) -> Boxed<'_, Result<Vec<ChainEntry>, Error>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn packs_loaded(&self) -> Boxed<'_, Result<(), Error>> {
        Box::pin(async { Ok(()) })
    }
}

/// The real search hub with its folders under DIR, bound to a host with its settings. The stores stay open as long as
/// the caller holds them.
pub(crate) async fn rig(dir: &Path) -> (Arc<Hub>, Arc<FakeHost>, urdr::Store, urdr::Store) {
    let (home, config) = (dir.join("home"), paths::config_dir(&env_of(dir)));
    let deny = crate::clock::blocking(move |b| {
        eitri::fs::create_dir_all(b, &home).unwrap();
        norn::deny::SharedDeny::load(b, &home, &config)
    })
    .await
    .unwrap();
    rig_under(dir, deny).await
}

/// The environment of a search whose folders are under DIR.
pub(crate) fn env_of(dir: &Path) -> Env {
    let home = dir.join("home");
    Env::new(
        &[(stig::HOME_VAR, home.to_str().unwrap())],
        rustix::process::geteuid().as_raw(),
    )
}

/// A host with its stores in DIR: `runtime.db`, which stays open as long as the caller holds it, and its handle.
pub(crate) async fn host_in(dir: &Path) -> (Arc<FakeHost>, urdr::Store, urdr::Handle) {
    let at = dir.to_owned();
    let (runtime_store, db, coord) = crate::clock::blocking(move |b| {
        let (store, db) = vitni::runtime_db::open(b, &at).unwrap();
        (
            store,
            db,
            norn::store::CoordDb::spawn(b, at.join("work.db")),
        )
    })
    .await
    .unwrap();
    let tree = saman::tree::Tree::strict("test-search-host", saman::tree::Mode::InOrder);
    let settings = Arc::new(hattr::Settings::new());
    let door = norn::project::Door::new(coord.clone());
    let bus = straumr::Bus::new(straumr::Limits::default());
    settings.bind_projects(door.clone());
    settings.publish_to(bus.clone());
    settings.start_turns(&tree);
    settings.open(dir.to_path_buf(), db.clone());
    settings.refresh().await;
    let host = Arc::new(FakeHost {
        settings,
        bus,
        door,
        said: Mutex::default(),
        editor: Mutex::new(Ok(Default::default())),
        overlay: Mutex::default(),
        held_in: Mutex::default(),
        anchors: Mutex::default(),
        settled: Mutex::default(),
        moves: Mutex::default(),
        moved: tokio::sync::watch::Sender::new(()),
        epoch: Mutex::default(),
        refuses: Mutex::default(),
        unknown: Mutex::default(),
        asked_providers: Mutex::default(),
        sent: Mutex::default(),
        rounds: Mutex::default(),
        look_came: tokio::sync::watch::Sender::new(true),
        question_came: tokio::sync::watch::Sender::new(true),
        touched_after: Mutex::default(),
        tree,
    });
    (host, runtime_store, db)
}

/// [`rig`] under the deny-list DENY.
pub(super) async fn rig_under(
    dir: &Path,
    deny: norn::deny::SharedDeny,
) -> (Arc<Hub>, Arc<FakeHost>, urdr::Store, urdr::Store) {
    let (host, runtime_store, db) = host_in(dir).await;
    let (kept_store, kept) = crate::search::kept::open(dir, &db, &urdr::disk::Disks::default())
        .await
        .unwrap();
    let hub = Hub::new(&host.tree);
    // a query waits for the first pass, however slow the machine is: its test judges the answer, not the time
    annall::done(
        hub.gate_wait.set(std::time::Duration::from_secs(60)),
        "methods",
    );
    hub.bind(Arc::<FakeHost>::downgrade(&host));
    hub.configure(
        &env_of(dir),
        deny,
        kept,
        Arc::new(hrafn::chunk::Parsers::text_only()),
        urdr::disk::Disks::default(),
    );
    (hub, host, runtime_store, kept_store)
}
