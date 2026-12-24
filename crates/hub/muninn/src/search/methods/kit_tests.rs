//! The hub's side of the search service, for the tests of the service: real settings, a real project table and a real
//! runtime database. What the service broadcasts is kept, and there is no gateway: no server, no vector provider.

use super::Hub;
use crate::host::{Anchored, Host, ProjectMove, VectorsProvider};
use hattr::host::{Base, Boxed};
use norn::write::memory::anchors::Verdict;
use runstav::paths::{self, Env};
use runstav::wire::Error;
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

pub(super) struct FakeHost {
    pub settings: Arc<hattr::Settings>,
    bus: straumr::Bus,
    door: norn::project::Door,
    runtime: urdr::Handle,
    /// Each broadcast, in order: its event and its data.
    pub said: Mutex<Vec<(String, Value)>>,
    /// What the user's editor holds and has not saved, or why nobody can say it.
    pub editor: Mutex<Result<crate::host::EditorTexts, String>>,
    /// What the overlay of each session holds.
    pub overlay: Mutex<hrafn::aside::Overlaid>,
    /// The records' folder and the anchored files; none when no mirror gives that folder.
    pub anchors: Mutex<Option<Anchored>>,
    /// Each verdict that a look handed on, in order.
    pub settled: Mutex<Vec<Verdict>>,
    /// Each step of a project that the search told, in order.
    pub moves: Mutex<Vec<ProjectMove>>,
    /// The newest opening.
    epoch: Mutex<u64>,
    /// Why the hub opens no project (none: it opens each).
    pub refuses: Mutex<Option<String>>,
    /// The owner of the settings' turns.
    tree: saman::tree::Tree,
}

impl FakeHost {
    /// Ends what the host owns.
    pub async fn end(&self) {
        self.tree.stop(&saman::Cancel::new()).await;
    }
}

impl Base for FakeHost {
    fn settings(&self) -> &Arc<hattr::Settings> {
        &self.settings
    }
    fn bus(&self) -> &straumr::Bus {
        &self.bus
    }
    fn broadcast(&self, event: &str, data: Value) {
        saman::lock(&self.said).push((event.to_owned(), data));
    }
}

/// Nothing is spent here.
struct NoLedger;

impl bifrost::engine::Ledger for NoLedger {
    fn spent(&self, _job: &str) -> bifrost::engine::BoxFuture<'_, Result<f64, String>> {
        Box::pin(async { Ok(0.0) })
    }
    fn record(&self, _row: bifrost::engine::SpendRow) -> bifrost::engine::BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

impl Host for FakeHost {
    /// One project: its epoch is the count of its openings.
    fn project_moved(&self, _id: &str, m: ProjectMove) -> Result<Option<u64>, String> {
        if matches!(m, ProjectMove::Opens { .. })
            && let Some(why) = saman::lock(&self.refuses).clone()
        {
            return Err(why);
        }
        let opens = u64::from(matches!(m, ProjectMove::Opens { .. }));
        saman::lock(&self.moves).push(m);
        let mut epoch = saman::lock(&self.epoch);
        *epoch += opens;
        Ok((*epoch > 0).then_some(*epoch))
    }
    fn door(&self) -> norn::project::Door {
        self.door.clone()
    }
    fn project_names<'a>(&'a self, at: &'a Path) -> Boxed<'a, villa::Result<Vec<String>>> {
        Box::pin(async move {
            let who = self.door.identify(at).await?;
            let slug = who
                .root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned());
            Ok(std::iter::once(who.id).chain(slug).collect())
        })
    }
    fn is_touched<'a>(&'a self, _root: &'a Path) -> Boxed<'a, bool> {
        Box::pin(async { false })
    }
    fn commit_links(
        &self,
        _shas: Vec<String>,
    ) -> Boxed<'_, HashMap<String, crate::search::history::graph::CommitLinks>> {
        Box::pin(async { HashMap::new() })
    }
    fn embedders(
        &self,
        _chain: &[hattr::providers::ChainStep],
    ) -> Result<Vec<crate::embed::ProviderEmbedder>, Error> {
        Ok(Vec::new())
    }
    fn vectors(&self) -> Vec<VectorsProvider> {
        Vec::new()
    }
    fn vectors_stamp(&self) -> Vec<String> {
        Vec::new()
    }
    fn provider_base(&self, _id: &str) -> Option<String> {
        None
    }
    fn ledger(&self) -> Arc<dyn bifrost::engine::Ledger> {
        Arc::new(NoLedger)
    }
    fn runtime_db(&self) -> Option<urdr::Handle> {
        Some(self.runtime.clone())
    }
    fn overlay_texts<'a>(
        &'a self,
        _session: &'a str,
        _root: &'a Path,
    ) -> Boxed<'a, villa::Result<hrafn::aside::Overlaid>> {
        let held = saman::lock(&self.overlay).clone();
        Box::pin(async move { Ok(held) })
    }
    fn unsaved_texts<'a>(
        &'a self,
        _root: &'a Path,
    ) -> Boxed<'a, villa::Result<crate::host::EditorTexts>> {
        let said = saman::lock(&self.editor).clone();
        Box::pin(async move { said.map_err(villa::Error::invalid) })
    }
    fn file_anchors(&self) -> Boxed<'_, villa::Result<Option<Anchored>>> {
        let held = saman::lock(&self.anchors).clone();
        Box::pin(async move { Ok(held) })
    }
    fn settle_anchors(&self, verdicts: Vec<Verdict>) -> Boxed<'_, villa::Result<()>> {
        saman::lock(&self.settled).extend(verdicts);
        Box::pin(async { Ok(()) })
    }
}

/// The real search hub with its folders under DIR, bound to a host with its settings. The stores stay open as long as
/// the caller holds them.
pub(super) async fn rig(dir: &Path) -> (Arc<Hub>, Arc<FakeHost>, urdr::Store, urdr::Store) {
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
    let (kept_store, kept) = crate::search::kept::open(dir, &db, &urdr::disk::Disks::default())
        .await
        .unwrap();
    let home = dir.join("home");
    let env = Env::new(
        &[(stig::HOME_VAR, home.to_str().unwrap())],
        rustix::process::geteuid().as_raw(),
    );
    let (at, config) = (home.clone(), paths::config_dir(&env));
    let deny = crate::clock::blocking(move |b| {
        eitri::fs::create_dir_all(b, &at).unwrap();
        norn::deny::SharedDeny::load(b, &at, &config)
    })
    .await
    .unwrap();
    let host = Arc::new(FakeHost {
        settings,
        bus,
        door,
        runtime: db,
        said: Mutex::default(),
        editor: Mutex::new(Ok(Default::default())),
        overlay: Mutex::default(),
        anchors: Mutex::default(),
        settled: Mutex::default(),
        moves: Mutex::default(),
        epoch: Mutex::default(),
        refuses: Mutex::default(),
        tree: tree.clone(),
    });
    let hub = Hub::new(&tree);
    hub.bind(Arc::<FakeHost>::downgrade(&host));
    hub.configure(
        &env,
        deny,
        kept,
        Arc::new(hrafn::chunk::Parsers::text_only()),
        urdr::disk::Disks::default(),
    );
    (hub, host, runtime_store, kept_store)
}
