//! The gateway in the hub (docs/develop/hub.md, "Registrations", "Forwarding", "Keys"; design §5.6, §6.2): the front
//! serves `gateway/register`, `gateway/unregister`, `gateway/keys`, `gateway/set-budget` and `spend` itself, and `bifrost` forwards the requests.
//!
//! - **Registrations** live in memory (what `bifrost` admits by) and in `runtime.db`'s `registration` table, keyed by
//!   the SHA-256 of their token: the token is answered once and kept nowhere.  The row is written before the answer.
//!   Each has an owner (the params' pid, else the caller's) and its start time; a registration whose owner is gone (a
//!   dead pid, or another start time) is pruned at start and the moment its owner ends (its pidfd: [`watch`]; no look
//!   on an interval), and so is one bound to a session at the moment that session closes.  One without a readable owner stays until it is unregistered (the Lisp's rule).
//! - **A chain is judged** when it is registered: a step whose provider is not in the table ("not configured"), does
//!   not speak Messages ("the gateway cannot carry it") or has no key ("no key") cannot be used; with none usable the
//!   registration is refused (`invalid-params`, path `chain`, every step's reason; fail closed).
//! - **The editor's token** (`gateway/editor-token`, call 15): a registration of class `editor` — no chain, budget or
//!   restrictions, agent `editor` in its spend rows — owned by the caller's process, on the loopback listener only (a
//!   row that says otherwise is dropped at start).  One per owner: a second call deletes the owner's earlier one.  It
//!   is a `registration` row like an agent's, so it is kept across a restart and pruned with its owner.
//! - **Keys** are held in memory only (`bifrost::keys::Keys`): never `runtime.db`, a file, a log or the
//!   environment.  The ids whose key is held are what `status`, the doctor and `gateway/keys-held` name; the front
//!   tells user subscribers `gateway/keys-changed` when that set changes.
//! - **The provider table** is the settings' (`crate::settings`: the settings files and the editor's `config/settings`
//!   overrides), replaced whole whenever they change; its last good copy is the settings' (it holds no key).  A keyed provider over clear-text `http` off loopback is applied, with a
//!   warning in the answer, logged once per provider per start (the user's answer 4).
//! - **The port:** `kv.gateway_port` is tried first, else a free one, and the result stored.  When the kept one is
//!   taken, the loopback registrations kept for it are dropped at start: a process squatting the old port collects
//!   only dead tokens.
//! - **Spend** is `work.db`'s `spend` table (`norn`): the engine records a row per request ([`WorkLedger`]), and the
//!   budget is read from it.  A job's budget is the registration's, else the job's `data.budget`.
//! - **Events:** the engine's `request`, `fallback`, `budget` and `gateway/need-keys` go to the subscribers.  The
//!   providers kept registrations need and whose key is absent at start are told to each new subscriber until a key
//!   comes.

use crate::front::Front;
use crate::sessions::Sessions;
use crate::shape;
use bifrost::admit::{Registry, token_hash};
use bifrost::budget::Price;
use bifrost::engine::{BoxFuture, Gateway, GatewayEvent, Ledger, SpendRow};
use bifrost::keys::Keys;
use bifrost::upstream::{Upstream, UpstreamOpts};
use bifrost::{Auth, Caps, Class, Kind, ListenerId, Provider, Registration, Restrictions, Step};
use muninn::host::VectorsProvider;
use norn::store::{CoordDb, CoordError};
use runstav::methods::Params;
use runstav::methods::gateway::{
    DataCollection, EditorToken, KeysHeld, OpenrouterRestrictions, ProviderAuth, ProviderCap,
    ProviderConfig, ProviderKind, ProviderWarning, RegisterParams, Registration as Registered,
    SetBudgetParams, Spend, SpendParams,
};
use runstav::methods::hub::GatewayStatus;
use runstav::types::{Id, ProviderKeys};
use runstav::wire::{Error, ErrorCode};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};
use tokio::net::{TcpListener, UnixListener};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// The kv keys.
const KV_PORT: &str = "gateway_port";

fn error(code: ErrorCode, message: impl ToString, path: Option<&str>) -> Error {
    Error::new(code, message.to_string()).with_path_opt(path.map(str::to_owned))
}

/// What the gateway's owner watch is told: a registration with this owner (pid and start time) was made, or a session
/// closed (its registrations go).
enum Seen {
    Owner(u32, u64),
    SessionEnded,
}

/// The one channel the registrations' writers tell [`watch`] on: the receiver is taken once, by the watch.
struct Feed {
    tx: tokio::sync::mpsc::UnboundedSender<Seen>,
    rx: Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<Seen>>>,
}

impl Default for Feed {
    fn default() -> Feed {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        Feed {
            tx,
            rx: Mutex::new(Some(rx)),
        }
    }
}

/// What a prune asks about one registration: its hash, its owner (pid and start) and why its session closed.
type Asked = (String, Option<(u32, u64)>, Option<String>);

fn internal(message: impl ToString) -> Error {
    error(ErrorCode::Internal, message, None)
}

fn invalid(path: &str, message: impl ToString) -> Error {
    error(ErrorCode::InvalidParams, message, Some(path))
}

/// Seconds since the epoch.
fn now() -> f64 {
    crate::clock::wall_secs()
}

fn read<T>(l: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    l.read().unwrap_or_else(PoisonError::into_inner)
}

fn write<T>(l: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    l.write().unwrap_or_else(PoisonError::into_inner)
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    saman::lock(m)
}

/// One registration as the hub keeps it.
#[derive(Clone)]
struct Kept {
    reg: Registration,
    /// The owner's pid and start time; none: it stays until unregistered.
    owner: Option<(u32, u64)>,
}

/// The registrations by token hash: what `bifrost` admits by.
#[derive(Default)]
struct Regs(RwLock<BTreeMap<String, Kept>>);

impl Registry for Regs {
    fn find(&self, hash: &str) -> Option<Registration> {
        read(&self.0).get(hash).map(|k| k.reg.clone())
    }
}

/// `work.db`'s `spend` table as the engine's ledger.
pub struct WorkLedger(pub CoordDb, pub Option<crate::budget::Budgets>);

impl Ledger for WorkLedger {
    fn spent(&self, job: &str) -> BoxFuture<'_, Result<f64, String>> {
        let job = job.to_owned();
        Box::pin(async move {
            match self
                .0
                .read(move |c| norn::read::spend::spend_sum(c, Some(&job), None, None))
                .await
            {
                Ok(s) => Ok(s.cost),
                // no work.db yet: nothing was recorded either
                Err(CoordError::NotReady { .. }) => Ok(0.0),
                Err(e) => Err(e.to_string()),
            }
        })
    }

    fn record(&self, row: SpendRow) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let provider = row.provider.clone();
            let booked = row
                .job
                .clone()
                .zip(self.1.clone())
                .map(|(j, b)| (j, b, row.cost));
            let r = norn::write::spend::SpendRow {
                job: row.job,
                task: row.task,
                agent: row.agent,
                provider: row.provider,
                model: row.model,
                input: row.input,
                output: row.output,
                cost: row.cost,
                status: row.status,
            };
            let at = now();
            if let Err(e) = self
                .0
                .write(
                    urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "gateway"),
                    move |tx| norn::write::spend::add_spend(tx, &r, at),
                )
                .await
            {
                tracing::warn!(provider, "a spend row was not recorded: {e}");
            } else if let Some((job, budgets, cost)) = booked {
                // the nested budgets count it; a limit it reaches is told to the budget consumer
                let hits = budgets.usd_spent(&job, cost);
                budgets.notify(hits);
            }
        })
    }
}

/// The front's gateway.
pub struct Gate {
    coord: CoordDb,
    regs: Arc<Regs>,
    providers: Arc<RwLock<BTreeMap<String, Provider>>>,
    /// The gateway's rule for old tool results (the settings' `agents.clear-*`, [`Gate::apply_clearing`]), shared with the
    /// engine.
    clearing: Arc<RwLock<Option<bifrost::rewrite::ClearPolicy>>>,
    /// The providers whose entry says `trusted`: document text may go to them off this machine.
    trusted: RwLock<BTreeSet<String>>,
    keys: Arc<RwLock<Keys>>,
    /// The ids whose key is held (`Keys` lists none).
    held: Mutex<BTreeSet<String>>,
    /// How many times each provider's key was set or revoked (never the key): what a project built from a remote
    /// source carries, so a token that arrives or changes later opens it again.
    key_gens: Mutex<BTreeMap<String, u64>>,
    /// Why keys are refused: the process could not be made not dumpable (`server::harden`), or no one said it was.
    /// Fails closed (design §6.2): `None` only once the server's hardening succeeded.
    keys_refused: Mutex<Option<String>>,
    db: OnceLock<urdr::Handle>,
    /// The nested budgets the gateway admits `usd` by ([`crate::budget`]).
    budgets: OnceLock<crate::budget::Budgets>,
    /// The editor token the hub's own embedder uses (memory only, made when first asked for).
    embed_token: OnceLock<String>,
    /// The engine and the loopback port, once it listens.
    engine: OnceLock<(Arc<Gateway>, u16)>,
    /// The kept port, when it was taken at start and the gateway listens on another: the tokens issued for it go.
    moved_from: Mutex<Option<u16>>,
    warnings: Mutex<Vec<ProviderWarning>>,
    /// Providers whose clear-text warning was logged since start.
    warned: Mutex<BTreeSet<String>>,
    /// Providers kept registrations need whose key was absent at start, told to each new subscriber.
    pending: Mutex<BTreeSet<String>>,
    requests: AtomicU64,
    errors: AtomicU64,
    fallbacks: AtomicU64,
    /// One registration change at a time: a row and memory change together, as one turn of this owner. It starts with the
    /// hub ([`Gate::start`]); before that, a change is refused.
    turns: saman::ordered::Ordered,
    /// Tells [`watch`] of a registration's owner and of a closed session: the events that prune.
    feed: Feed,
    /// The stop tree the listener's task and the turns started in: kept, so the tree outlives them whoever drops first.
    owners: OnceLock<saman::tree::Tree>,
    /// Set by the drop: the listener was asked to end (the tree's drop then ends it; a strict tree sees no leak).
    dropped: Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for Gate {
    /// Only asks: the owners end by themselves, and nothing waits for them here.
    fn drop(&mut self) {
        self.dropped
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.turns.stop();
    }
}

impl Gate {
    /// No registration, provider or key yet; spend through COORD.
    pub fn new(coord: CoordDb) -> Gate {
        Gate {
            coord,
            regs: Arc::new(Regs::default()),
            providers: Arc::new(RwLock::new(BTreeMap::new())),
            clearing: Arc::new(RwLock::new(None)),
            trusted: RwLock::new(BTreeSet::new()),
            keys: Arc::new(RwLock::new(Keys::new())),
            held: Mutex::new(BTreeSet::new()),
            key_gens: Mutex::new(BTreeMap::new()),
            keys_refused: Mutex::new(Some("the hub was not hardened".into())),
            db: OnceLock::new(),
            budgets: OnceLock::new(),
            embed_token: OnceLock::new(),
            engine: OnceLock::new(),
            moved_from: Mutex::new(None),
            warnings: Mutex::new(Vec::new()),
            warned: Mutex::new(BTreeSet::new()),
            pending: Mutex::new(BTreeSet::new()),
            requests: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            fallbacks: AtomicU64::new(0),
            turns: saman::ordered::Ordered::new("gateway-registrations"),
            feed: Feed::default(),
            owners: OnceLock::new(),
            dropped: Arc::default(),
        }
    }

    /// The watch's end of the feed (once).
    fn take_feed(&self) -> Option<tokio::sync::mpsc::UnboundedReceiver<Seen>> {
        lock(&self.feed.rx).take()
    }

    /// A registration with OWNER is kept now: the watch waits for that process to end.
    fn owner_kept(&self, owner: Option<(u32, u64)>) {
        if let Some((pid, start)) = owner
            && self.feed.tx.send(Seen::Owner(pid, start)).is_err()
        {
            tracing::debug!("the gateway's owner watch ended");
        }
    }

    /// A session closed: the registrations bound to it go (the watch prunes).
    pub fn session_ended(&self) {
        if self.feed.tx.send(Seen::SessionEnded).is_err() {
            tracing::debug!("the gateway's owner watch ended");
        }
    }

    /// The owner of the registration changes started in TREE, on the runtime the caller runs in, before the first one.
    pub fn start(&self, tree: &saman::tree::Tree) {
        self.turns.start(tree);
        self.keep(tree);
    }

    /// TREE kept (the first one): it outlives the owners that started in it.
    fn keep(&self, tree: &saman::tree::Tree) {
        // a second tree is not kept: the owners in it are the caller's
        if self.owners.set(tree.clone()).is_err() {
            tracing::debug!("the gateway keeps its first stop tree");
        }
    }

    /// Registrations and the provider table are kept in DB (`runtime.db`; once, at start).
    pub fn open_store(&self, db: urdr::Handle) {
        if self.db.set(db).is_err() {
            tracing::warn!("the gateway's store was given twice: the first is kept");
        }
    }

    /// The budgets (once, before [`Gate::listen`]).
    pub fn attach_budgets(&self, b: crate::budget::Budgets) {
        annall::done(self.budgets.set(b), "gateway");
    }

    /// The spend ledger the engine records through, for spend that does not pass the engine (a remote vector server's
    /// embeds, the embeds this hub serves).
    pub(crate) fn ledger(&self) -> Arc<dyn Ledger> {
        Arc::new(WorkLedger(self.coord.clone(), self.budgets.get().cloned()))
    }

    fn db(&self) -> Result<&urdr::Handle, Error> {
        self.db
            .get()
            .ok_or_else(|| internal("runtime.db is not open: no gateway"))
    }

    fn engine(&self) -> Result<&(Arc<Gateway>, u16), Error> {
        self.engine
            .get()
            .ok_or_else(|| internal("the gateway is not listening"))
    }

    /// The gateway's port on 127.0.0.1, once it listens.
    pub fn port(&self) -> Option<u16> {
        self.engine.get().map(|e| e.1)
    }

    /// Listen on 127.0.0.1: PORT when given (`--gateway-port`, test hooks), else `kv.gateway_port`, else a free one;
    /// the port is stored.  A kept port that is taken is remembered, so [`Gate::restore`] drops the tokens issued for
    /// it.  The engine's events come out of the receiver ([`run_events`]).  The listener's task is an owner of TREE: its
    /// stop closes the port.
    pub async fn listen(
        &self,
        port: Option<u16>,
        tree: &saman::tree::Tree,
    ) -> villa::Result<mpsc::UnboundedReceiver<GatewayEvent>> {
        let kept = match self.db.get() {
            Some(db) => kv_get(db, KV_PORT).await.and_then(|p| p.parse().ok()),
            None => None,
        };
        let listener = match port.or(kept) {
            Some(p) => match TcpListener::bind(("127.0.0.1", p)).await {
                Ok(l) => l,
                // the stored port is taken now: any free one (a port asked for is not given up on)
                Err(e) if port.is_none() => {
                    tracing::warn!(
                        "the gateway's port {p} is taken ({e}): another one, and the tokens issued for {p} go"
                    );
                    *lock(&self.moved_from) = Some(p);
                    TcpListener::bind(("127.0.0.1", 0)).await?
                }
                Err(e) => {
                    return Err(villa::Error::invalid(format!(
                        "cannot listen on 127.0.0.1:{p}: {e}"
                    )));
                }
            },
            None => TcpListener::bind(("127.0.0.1", 0)).await?,
        };
        let port = listener.local_addr()?.port();
        if let Some(db) = self.db.get() {
            kv_set(db, KV_PORT, &port.to_string()).await;
        }
        let upstream = Upstream::new(UpstreamOpts::default())
            .map_err(|e| villa::Error::invalid(format!("no upstream client: {e}")))?;
        let (tx, rx) = mpsc::unbounded_channel();
        let gw = Gateway::new(
            self.regs.clone(),
            self.providers.clone(),
            self.keys.clone(),
            Arc::new(WorkLedger(self.coord.clone(), self.budgets.get().cloned())),
            tx,
            upstream,
            self.clearing.clone(),
        );
        if let Some(recorder) = crate::recording::tap() {
            gw.set_tap(recorder);
        }
        if let Some(usd) = crate::recording::caps().and_then(|c| c.usd) {
            gw.set_run_budget(usd);
        }
        if self.engine.set((gw.clone(), port)).is_err() {
            return Err(villa::Error::invalid("the gateway listens already"));
        }
        // a test's barrier waits until every request it saw answered has its events in the channel
        #[cfg(feature = "test-hooks")]
        {
            let in_flight = gw.in_flight();
            crate::clock::outside("gateway:requests", move || in_flight.get());
        }
        // not on the virtual clock's tracking (an advance does not wait for a listener): a plain task, owned by the tree
        let serving = crate::clock::spawn_untracked(
            module_path!(),
            bifrost::listen::serve_tcp(gw, listener, port),
        );
        self.keep(tree);
        let dropped = self.dropped.clone();
        tree.add(
            saman::tree::Spec::new("gateway-tcp", saman::tree::Kind::Task)
                .asked(move || dropped.load(std::sync::atomic::Ordering::SeqCst)),
            move || Box::pin(async move { saman::tree::End::of_task(serving.stop().await) }),
        );
        tracing::info!(port, "the gateway on 127.0.0.1:{port}");
        Ok(rx)
    }

    /// The embedders of the providers of kind `tei` and `ollama` that can embed (by id), through this gateway's
    /// loopback listener with an editor token of its own (kept in memory only, never in `runtime.db`).  An Ollama
    /// provider embeds with the model the embed role's CHAIN names for it, and is left out when the chain names none.
    /// None while replaying a recording: a replayed provider is the replayer, which has no vectors recorded.
    /// Err: the gateway is not listening.
    pub fn embedders(
        &self,
        chain: &[crate::settings::ChainStep],
    ) -> Result<Vec<muninn::embed::ProviderEmbedder>, Error> {
        let (_, port) = self.engine()?;
        if crate::recording::replaying() {
            return Ok(Vec::new());
        }
        let found: Vec<(String, Kind, String)> = read(&self.providers)
            .values()
            .filter(|p| {
                matches!(p.kind, Kind::Tei | Kind::Ollama)
                    && p.caps.embed
                    && chain.iter().any(|s| s.provider == p.id)
            })
            .map(|p| (p.id.clone(), p.kind, p.base.to_string()))
            .collect();
        if found.is_empty() {
            return Ok(Vec::new());
        }
        let token = self.hub_embed_token()?;
        let trusted = read(&self.trusted).clone();
        let mut out = Vec::new();
        for (id, kind, base) in found {
            let marked = trusted.contains(&id);
            match kind {
                Kind::Tei => out.push(
                    muninn::embed::ProviderEmbedder::tei(*port, token.clone(), &id, &base)
                        .marked_trusted(marked),
                ),
                _ => {
                    if let Some(model) = chain
                        .iter()
                        .find(|s| s.provider == id)
                        .and_then(|s| s.model.as_deref())
                    {
                        out.push(
                            muninn::embed::ProviderEmbedder::ollama(
                                *port,
                                token.clone(),
                                &id,
                                &base,
                                model,
                            )
                            .marked_trusted(marked),
                        );
                    }
                }
            }
        }
        Ok(out)
    }

    /// The `vectors` providers (another machine's `embed serve`): id, URL, the token its `key_env` handed over (never
    /// logged), and whether it is trusted with text. None while replaying a recording.
    pub(crate) fn vectors(&self) -> Vec<VectorsProvider> {
        use secrecy::ExposeSecret as _;
        if crate::recording::replaying() {
            return Vec::new();
        }
        let trusted = read(&self.trusted).clone();
        let keys = read(&self.keys);
        read(&self.providers)
            .values()
            .filter(|p| p.kind == Kind::Vectors)
            .map(|p| VectorsProvider {
                id: p.id.clone(),
                url: p.base.to_string().trim_end_matches('/').to_owned(),
                token: keys
                    .get(&p.id)
                    .map(|k| hulda::Secret::new(k.expose_secret().to_owned())),
                trusted: trusted.contains(&p.id),
            })
            .collect()
    }

    /// What an open project's remote sources were built from, one entry per `vectors` provider: its URL, trust and how
    /// often its key was set or revoked (a token handed over after the open, or changed, is another stamp).
    pub(crate) fn vectors_stamp(&self) -> Vec<String> {
        let gens = lock(&self.key_gens).clone();
        self.vectors()
            .into_iter()
            .map(|v| {
                let g = gens.get(&v.id).copied().unwrap_or(0);
                format!("vectors:{}:{}:{}:keys{g}", v.id, v.url, v.trusted)
            })
            .collect()
    }

    fn bump_key_gen(&self, id: &str) {
        *lock(&self.key_gens).entry(id.to_owned()).or_insert(0) += 1;
    }

    /// `runtime.db`, once the gateway has it.
    pub(crate) fn runtime_db(&self) -> Option<urdr::Handle> {
        self.db.get().cloned()
    }

    /// Provider ID's URL, as the table has it.
    pub fn base_of(&self, id: &str) -> Option<String> {
        read(&self.providers).get(id).map(|p| p.base.to_string())
    }

    /// The editor token the hub's own embedders use (made when first asked for, and forwarding from then on).  It is
    /// the hub's, no one's registration: `status` does not count it ([`Gate::status`]).
    fn hub_embed_token(&self) -> Result<String, Error> {
        if let Some(t) = self.embed_token.get() {
            return Ok(t.clone());
        }
        let t = token().map_err(|e| internal(format!("no token: {e}")))?;
        // inserted by the one call that sets it: two first calls at once leave one token forwarding, not two
        Ok(self
            .embed_token
            .get_or_init(|| {
                crate::recording::secret(&t);
                write(&self.regs.0).insert(
                    token_hash(t.as_bytes()),
                    Kept {
                        reg: Registration::editor(),
                        owner: None,
                    },
                );
                t
            })
            .clone())
    }

    /// At start, after the sessions came back: the last provider table, then the registrations of live owners (each
    /// bound to its session's socket again), the others deleted; the providers they need whose key is absent are kept
    /// to tell each new subscriber.  When the kept port was taken ([`Gate::listen`]), every loopback registration (the
    /// editor's tokens, agents' on 127.0.0.1) is deleted: its holder still knows the old port, where whoever took it
    /// would collect the token, so it must ask again (the editor does on its next proven connect).
    pub async fn restore(&self, sessions: &Sessions) {
        let Ok(db) = self.db() else { return };
        let moved_from = *lock(&self.moved_from);
        let rows = match rows(db).await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("cannot read runtime.db's registrations: {e}");
                return;
            }
        };
        // each row's fate first (the sessions' answers, the sockets bound again); the rows and the map change together
        // after, as one turn of the registrations' owner
        let mut fates: Vec<(String, Option<Kept>)> = Vec::new();
        for (hash, row) in rows {
            let kept = match self.kept_of(&row) {
                Ok(k) => k,
                Err(why) => {
                    tracing::warn!("dropped a registration that does not read: {why}");
                    fates.push((hash, None));
                    continue;
                }
            };
            if let Some(why) = gone(&kept, sessions).await {
                tracing::info!(agent = kept.reg.agent, "dropped a registration: {why}");
                fates.push((hash, None));
                continue;
            }
            if let Some(old) = moved_from
                && kept.reg.listener == ListenerId::Loopback
            {
                tracing::warn!(
                    agent = kept.reg.agent,
                    "dropped a registration: its token was issued for port {old}, which another process holds now"
                );
                fates.push((hash, None));
                continue;
            }
            if let ListenerId::Session(sid) = &kept.reg.listener
                && let Err(e) = self.session_socket(sessions, sid).await
            {
                tracing::warn!(sid, "dropped a registration: {}", e.message);
                fates.push((hash, None));
                continue;
            }
            fates.push((hash, Some(kept)));
        }
        let (regs, store) = (self.regs.clone(), db.clone());
        let owners: Vec<(u32, u64)> = fates
            .iter()
            .filter_map(|(_, k)| k.as_ref()?.owner)
            .collect();
        let applied = self
            .turns
            .run(async move {
                for (hash, kept) in fates {
                    match kept {
                        Some(kept) => {
                            write(&regs.0).insert(hash, kept);
                        }
                        None => delete(&store, &hash).await,
                    }
                }
            })
            .await;
        if let Err(e) = applied {
            tracing::warn!("the restored registrations were not applied: {e}");
            return;
        }
        for owner in owners {
            self.owner_kept(Some(owner));
        }
        let missing = self.missing_keys();
        if !missing.is_empty() {
            tracing::info!(
                providers = ?missing,
                "kept registrations need keys the hub does not hold: an editor hands them over"
            );
        }
        *lock(&self.pending) = missing;
    }

    /// The providers the registrations' chains need whose key is not held.
    fn missing_keys(&self) -> BTreeSet<String> {
        let providers = read(&self.providers);
        let keys = read(&self.keys);
        read(&self.regs.0)
            .values()
            .flat_map(|k| k.reg.chain.iter())
            .filter(|s| {
                providers.get(&s.provider).is_some_and(Provider::needs_key)
                    && keys.get(&s.provider).is_none()
            })
            .map(|s| s.provider.clone())
            .collect()
    }

    /// `gateway/need-keys`' data for a new subscriber, while kept registrations need keys.
    pub fn pending_need_keys(&self) -> Option<Value> {
        let pending = lock(&self.pending);
        (!pending.is_empty()).then(|| json!({"providers": pending.iter().collect::<Vec<_>>()}))
    }

    /// Prune the registrations whose owner is gone or whose session closed (each tick).
    pub async fn prune(&self, sessions: &Sessions) {
        let Ok(db) = self.db() else { return };
        let asked: Vec<Asked> = read(&self.regs.0)
            .iter()
            .map(|(h, k)| (h.clone(), k.owner, closed(k, sessions)))
            .collect();
        let mut gone: Vec<(String, String)> = Vec::new();
        for (hash, owner, closed) in asked {
            if let Some(why) = owner_gone(owner).await.or(closed) {
                gone.push((hash, why));
            }
        }
        if gone.is_empty() {
            return;
        }
        let (regs, store) = (self.regs.clone(), db.clone());
        let pruned = self
            .turns
            .run(async move {
                for (hash, why) in gone {
                    let removed = write(&regs.0).remove(&hash);
                    delete(&store, &hash).await;
                    if let Some(k) = removed {
                        tracing::info!(agent = k.reg.agent, "pruned a registration: {why}");
                    }
                }
            })
            .await;
        if let Err(e) = pruned {
            tracing::warn!("the prune was not applied: {e}");
        }
    }

    /// `gateway/register` from a connection whose peer is PEER_PID.
    pub async fn register(
        &self,
        p: RegisterParams,
        peer_pid: Option<i32>,
        sessions: &Sessions,
    ) -> Result<Registered, Error> {
        let RegisterParams {
            chain,
            job,
            task,
            agent,
            budget,
            openrouter,
            keys,
            owner,
            sid,
        } = p;
        // the keys first: memory only, and only in a hub that keeps other processes out of it
        if let Some(k) = keys {
            self.protects_keys()?;
            self.take_keys(k);
        }
        let (restrictions, kept_or) = match &openrouter {
            Some(o) => restrictions(o)?,
            None => (None, None),
        };
        let steps = chain
            .into_inner()
            .into_iter()
            .enumerate()
            .map(|(i, s)| step(i, s.into_inner()))
            .collect::<Result<Vec<_>, _>>()?;
        self.judge(&steps)?;
        let job = job.map(|j| j.as_str().to_owned());
        let budget = match (budget, &job) {
            (Some(b), _) => Some(b.get()),
            (None, Some(j)) => self.job_budget(j).await,
            (None, None) => None,
        };
        let owner = saman::blocking::FS
            .run("gateway-owner", move |b| owner_of(b, owner, peer_pid))
            .await
            .map_err(|e| internal(format!("the owner's start time: {e}")))??;
        let token = token().map_err(|e| internal(format!("no token: {e}")))?;
        crate::recording::secret(&token);
        let hash = token_hash(token.as_bytes());
        let db = self.db()?;
        let port = self.engine()?.1;
        let (listener, url, socket) = match sid {
            Some(sid) => {
                let sid = sid.as_str().to_owned();
                let path = self.session_socket(sessions, &sid).await?;
                (ListenerId::Session(sid), None, Some(path))
            }
            None => (
                ListenerId::Loopback,
                Some(format!("http://127.0.0.1:{port}")),
                None,
            ),
        };
        let kept = Kept {
            reg: Registration {
                class: Class::Agent,
                job,
                task: task.map(|t| t.as_str().to_owned()),
                agent: agent.map(|a| a.as_str().to_owned()),
                chain: steps,
                budget,
                openrouter: restrictions,
                listener,
            },
            owner,
        };
        // the row before the answer (and before the token admits anything); the row and the map change together, as one
        // turn of the registrations' owner
        let kept_owner = kept.owner;
        let (regs, store) = (self.regs.clone(), db.clone());
        self.turns
            .run(async move {
                insert(&store, &hash, &kept, openrouter.as_ref())
                    .await
                    .map_err(|e| {
                        internal(format!("cannot record the registration in runtime.db: {e}"))
                    })?;
                write(&regs.0).insert(hash, kept);
                Ok::<(), Error>(())
            })
            .await
            .map_err(|e| internal(e.to_string()))??;
        self.owner_kept(kept_owner);
        Ok(Registered {
            token,
            url,
            socket: socket.map(|p| p.to_string_lossy().into_owned()),
            openrouter: kept_or,
        })
    }

    /// Session SID's `gateway.sock`, served by the engine until the session closes.
    async fn session_socket(&self, sessions: &Sessions, sid: &str) -> Result<PathBuf, Error> {
        let gw = self.engine()?.0.clone();
        let id = ListenerId::Session(sid.to_owned());
        sessions
            .gateway_socket(sid, move |l: UnixListener, cancel: CancellationToken| {
                sessions.serve(module_path!(), async move {
                    tokio::select! {
                        () = cancel.cancelled() => {}
                        () = bifrost::listen::serve_unix(gw, l, id) => {}
                    }
                });
            })
            .await
    }

    /// The registration's chain, judged: at least one step usable now, else every step's reason.
    fn judge(&self, steps: &[Step]) -> Result<(), Error> {
        if steps.is_empty() {
            return Err(invalid("chain", "a chain has at least one step"));
        }
        let providers = read(&self.providers);
        let keys = read(&self.keys);
        let mut reasons = Vec::new();
        for s in steps {
            let why = match providers.get(&s.provider) {
                None => "not configured",
                Some(p) if p.wires == bifrost::Wires::default() => "the gateway cannot carry it",
                Some(p) if p.needs_key() && keys.get(&s.provider).is_none() => "no key",
                Some(_) => return Ok(()),
            };
            reasons.push((s.provider.as_str(), why));
        }
        let text = if reasons.iter().all(|(_, why)| *why == "no key") {
            let names: Vec<&str> = reasons.iter().map(|(p, _)| *p).collect();
            format!(
                "No key for {} in the drgnx hub: an editor hands its keys over when it connects",
                names.join(", ")
            )
        } else {
            let each: Vec<String> = reasons.iter().map(|(p, w)| format!("{p}: {w}")).collect();
            format!("no step of the chain can be used: {}", each.join("; "))
        };
        Err(invalid("chain", text))
    }

    /// Job JOB's `data.budget` in work.db, when it has one.
    async fn job_budget(&self, job: &str) -> Option<f64> {
        let j = job.to_owned();
        match self.coord.read(move |c| norn::read::jobs::job(c, &j)).await {
            Ok(Some(job)) => job
                .data
                .as_ref()
                .and_then(|d| d.get("budget"))
                .and_then(Value::as_f64),
            Ok(None) | Err(CoordError::NotReady { .. }) => None,
            Err(e) => {
                tracing::warn!(job, "the job's budget does not read: {e}");
                None
            }
        }
    }

    /// `gateway/unregister`: the token no longer forwards (true, as there is nothing to say otherwise).
    pub async fn unregister(&self, token: &str) -> Result<bool, Error> {
        let db = self.db()?;
        let hash = token_hash(token.as_bytes());
        let (regs, store) = (self.regs.clone(), db.clone());
        self.turns
            .run(async move {
                write(&regs.0).remove(&hash);
                delete(&store, &hash).await;
            })
            .await
            .map_err(|e| internal(e.to_string()))?;
        Ok(true)
    }

    /// `gateway/editor-token` from a connection whose peer is PEER_PID: a registration of class `editor` owned by that
    /// process (with its start time), good on the loopback listener only.  The owner's earlier editor tokens go
    /// first, so a reconnecting editor rotates; the row is written before the answer.
    pub async fn editor_token(&self, peer_pid: Option<i32>) -> Result<EditorToken, Error> {
        let owner = saman::blocking::FS
            .run("gateway-owner", move |b| owner_of(b, None, peer_pid))
            .await
            .map_err(|e| internal(format!("the owner's start time: {e}")))??
            .ok_or_else(|| {
                error(
                    ErrorCode::NotAllowed,
                    "an editor token needs its owner, and the caller's process cannot be read",
                    None,
                )
            })?;
        let token = token().map_err(|e| internal(format!("no token: {e}")))?;
        crate::recording::secret(&token);
        let hash = token_hash(token.as_bytes());
        let db = self.db()?;
        let port = self.engine()?.1;
        let kept = Kept {
            reg: Registration::editor(),
            owner: Some(owner),
        };
        let (regs, store) = (self.regs.clone(), db.clone());
        self.turns
            .run(async move {
                let earlier: Vec<String> = read(&regs.0)
                    .iter()
                    .filter(|(_, k)| k.reg.class == Class::Editor && k.owner == Some(owner))
                    .map(|(h, _)| h.clone())
                    .collect();
                for h in &earlier {
                    write(&regs.0).remove(h);
                    delete(&store, h).await;
                }
                insert(&store, &hash, &kept, None).await.map_err(|e| {
                    internal(format!(
                        "cannot record the editor's token in runtime.db: {e}"
                    ))
                })?;
                write(&regs.0).insert(hash, kept);
                Ok::<(), Error>(())
            })
            .await
            .map_err(|e| internal(e.to_string()))??;
        self.owner_kept(Some(owner));
        Ok(EditorToken {
            token: hulda::Secret::new(token),
            url: format!("http://127.0.0.1:{port}"),
        })
    }

    /// `gateway/keys-held`: the ids whose key the hub holds, never a key.
    pub fn keys_held(&self) -> KeysHeld {
        KeysHeld {
            providers: lock(&self.held)
                .iter()
                .filter_map(|id| Id::new(id.as_str()).ok())
                .collect(),
        }
    }

    /// The server's hardening (`server::harden`): `Ok` lets keys in, an `Err` says why they are refused.
    pub fn set_hardened(&self, hardened: villa::Result<()>) {
        *lock(&self.keys_refused) = hardened.err().map(|e| e.message().to_owned());
    }

    /// `not-allowed` at `keys` while this hub cannot keep other processes out of its memory (design §6.2, fail
    /// closed): `gateway/keys` and a `gateway/register` that carries keys are refused, and nothing is taken.
    pub fn protects_keys(&self) -> Result<(), Error> {
        match &*lock(&self.keys_refused) {
            None => Ok(()),
            Some(why) => Err(Error::new(
                ErrorCode::NotAllowed,
                format!("this hub cannot protect keys: {why}"),
            )
            .with_path("keys")),
        }
    }

    /// `gateway/keys` (and a registration's `keys`): to memory, nowhere else.  Callers check `protects_keys` first.
    pub fn take_keys(&self, keys: ProviderKeys) {
        let pairs: Vec<_> = keys.into_pairs().collect();
        let ids: Vec<String> = pairs.iter().map(|(id, _)| id.clone()).collect();
        write(&self.keys).set_many(pairs);
        let mut held = lock(&self.held);
        let mut pending = lock(&self.pending);
        for id in ids {
            self.bump_key_gen(&id);
            pending.remove(&id);
            held.insert(id);
        }
    }

    /// `gateway/revoke-key`: the hub forgets PROVIDER's key (zeroed); whether it held one.  The next request for that
    /// provider finds no key (the editor's route says `no key`, an agent's chain moves on), and the hub asks again
    /// only when an agent needs it (`gateway/need-keys`).  A request already sent upstream finished with the key.
    pub fn revoke_key(&self, provider: &str) -> bool {
        let had = write(&self.keys).remove(provider);
        lock(&self.held).remove(provider);
        if had {
            self.bump_key_gen(provider);
        }
        had
    }

    /// A registration for one of the hub's own sessions (booked under JOB): the token its agent gets, good on the
    /// loopback listener (the URL) or, with SID, on that session's `gateway.sock` only (the socket; its MCP session
    /// must be open), which a sandboxed agent reaches through its relay.  Owned by this hub process, so a restart
    /// prunes it and the resumed session registers again.  The session's nested `usd` limit becomes the
    /// registration's budget ([`Gate::follow_budget`]).
    pub async fn register_session(
        &self,
        chain: Vec<(String, Option<String>)>,
        job: &str,
        agent: &str,
        scope: &runstav::methods::timeline::BudgetScope,
        sessions: &Sessions,
        sid: Option<&str>,
    ) -> Result<Registered, Error> {
        let chain: Vec<Value> = chain.into_iter().map(|(p, m)| json!([p, m])).collect();
        let mut params = json!({
            "chain": chain, "job": job, "agent": agent, "owner": std::process::id(),
        });
        if let Some(sid) = sid {
            params["sid"] = json!(sid);
        }
        let p: RegisterParams =
            serde_json::from_value(params).map_err(|e| invalid("chain", e.to_string()))?;
        let r = self.register(p, None, sessions).await?;
        if let Some(b) = self.budgets.get() {
            b.bind_job(job, scope);
            self.follow_budget(b, job).await;
        }
        Ok(r)
    }

    /// Job JOB's registrations carry what its session may still spend: the job's spend so far plus the nested
    /// `usd` remaining (the engine refuses at spend >= budget).  A job with no `usd` limit above it keeps its budget.
    pub async fn follow_budget(&self, budgets: &crate::budget::Budgets, job: &str) {
        let Some(left) = budgets.usd_left(job) else {
            return;
        };
        let spent = self.job_spent(job).await;
        if let Err(e) = self.set_budget_raw(job, spent + left).await {
            tracing::warn!(job, "the nested budget was not applied: {}", e.message);
        }
    }

    async fn job_spent(&self, job: &str) -> f64 {
        let j = job.to_owned();
        self.coord
            .read(move |c| norn::read::spend::spend_sum(c, Some(&j), None, None))
            .await
            .map_or(0.0, |s| s.cost)
    }

    /// `gateway/set-budget`: every registration of the job gets the budget, in memory and in `runtime.db`.
    pub async fn set_budget(&self, p: SetBudgetParams) -> Result<bool, Error> {
        self.set_budget_raw(p.job.as_str(), p.budget.get()).await
    }

    async fn set_budget_raw(&self, job: &str, budget: f64) -> Result<bool, Error> {
        let db = self.db()?.clone();
        let job = job.to_owned();
        let regs = self.regs.clone();
        self.turns
            .run(async move {
                for k in write(&regs.0).values_mut() {
                    if k.reg.job.as_deref() == Some(job.as_str()) {
                        k.reg.budget = Some(budget);
                    }
                }
                db.write(move |c| {
                    Ok(c.execute(
                        "update registration set budget = ?1 where job = ?2",
                        (budget, job),
                    )?)
                })
                .await
                .map_err(|e| internal(format!("cannot record the budget in runtime.db: {e}")))?;
                Ok::<bool, Error>(true)
            })
            .await
            .map_err(|e| internal(e.to_string()))?
    }

    /// The settings' rule for old tool results (`agents.clear-trigger`, `-keep`, `-at-least`) is the gateway's from now
    /// on ([`crate::front::Front::apply_settings`], on the settings' change). The tools that keep their results are the
    /// ones the tool table marks `keep`, named as a hub-run agent sees them (`mcp__drgnx__TOOL`). A trigger of 0 turns the
    /// clearing off.
    pub fn apply_clearing(&self, (trigger, keep, at_least): (u32, u32, u32)) {
        let keep_tools = verk::table::TOOL_TABLE
            .iter()
            .filter(|r| r.result() == verk::table::ResultMark::Keep)
            .map(|r| format!("mcp__drgnx__{}", r.tool))
            .chain(std::iter::once("mcp__drgnx__tx".to_owned()))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        *write(&self.clearing) = (trigger > 0).then_some(bifrost::rewrite::ClearPolicy {
            trigger_tokens: trigger,
            keep_uses: keep,
            clear_at_least: at_least,
            keep_tools,
        });
    }

    /// TABLE made the provider table (the settings', [`crate::front::Front::apply_settings`]): its warnings, or the
    /// first provider that does not convert (nothing changed).  The clear-text warnings are logged once per provider
    /// per start.
    pub fn apply(&self, table: &[ProviderConfig]) -> Result<Vec<ProviderWarning>, Error> {
        let mut next = BTreeMap::new();
        let mut warnings = Vec::new();
        for (i, c) in table.iter().enumerate() {
            let mut p = provider(c).map_err(|e| invalid(&format!("providers[{i}].base"), e))?;
            let base = c.base.base();
            if p.needs_key() && base.clear_text {
                let id = c.id.as_str();
                warnings.push(ProviderWarning {
                    provider: id.to_owned(),
                    text: format!(
                        "{id}'s key travels in clear text over http://{}; use https",
                        base.url.host
                    ),
                });
            }
            // a replayed run: every provider is the recording's, on the replayer, keyless
            if let Some((base, auth)) = crate::recording::replayed(&p.id) {
                p.base = base;
                p.auth = auth;
            }
            next.insert(p.id.clone(), p);
        }
        *write(&self.providers) = next;
        *write(&self.trusted) = table
            .iter()
            .filter(|c| c.trusted == Some(true))
            .map(|c| c.id.as_str().to_owned())
            .collect();
        {
            let mut warned = lock(&self.warned);
            for w in &warnings {
                if warned.insert(w.provider.clone()) {
                    tracing::warn!(provider = w.provider, "{}", w.text);
                }
            }
        }
        *lock(&self.warnings) = warnings.clone();
        Ok(warnings)
    }

    /// `spend` for CALLER (an agent: its own job's).
    pub async fn spend(
        &self,
        caller: &crate::dispatch::Caller,
        p: SpendParams,
    ) -> Result<Spend, Error> {
        let mut params = Params::Spend(p);
        shape::params(caller, &mut params)?;
        let Params::Spend(p) = params else {
            return Err(internal("spend's params changed kind"));
        };
        let job = p.job.map(|j| j.as_str().to_owned());
        let task = p.task.map(|t| t.as_str().to_owned());
        let agent = p.agent.map(|a| a.as_str().to_owned());
        let sum = self
            .coord
            .read(move |c| {
                norn::read::spend::spend_sum(c, job.as_deref(), task.as_deref(), agent.as_deref())
            })
            .await;
        match sum {
            Ok(s) => Ok(Spend {
                input: s.input,
                output: s.output,
                cost: s.cost,
                requests: s.requests,
            }),
            Err(CoordError::NotReady { .. }) => Ok(Spend {
                input: 0,
                output: 0,
                cost: 0.0,
                requests: 0,
            }),
            Err(e) => Err(internal(e.to_string())),
        }
    }

    /// `status`'s `gateway`.  `registrations` counts the agents' and editors', not the hub's own embedders' token.
    pub fn status(&self) -> GatewayStatus {
        let (port, (bytes_in, bytes_out)) = match self.engine.get() {
            Some((gw, port)) => (Some(u64::from(*port)), gw.traffic()),
            None => (None, (0, 0)),
        };
        let own = self.embed_token.get().map(|t| token_hash(t.as_bytes()));
        GatewayStatus {
            port,
            registrations: read(&self.regs.0)
                .keys()
                .filter(|h| Some(*h) != own.as_ref())
                .count() as u64,
            requests: self.requests.load(Ordering::Relaxed),
            errors: self.errors.load(Ordering::Relaxed),
            fallbacks: self.fallbacks.load(Ordering::Relaxed),
            bytes_in,
            bytes_out,
            providers: read(&self.providers).len() as u64,
            keys_held: lock(&self.held).iter().cloned().collect(),
            keys_refused: lock(&self.keys_refused).clone(),
            warnings: lock(&self.warnings).clone(),
        }
    }

    /// A registration as `runtime.db` has it, made a kept one.
    fn kept_of(&self, row: &Row) -> Result<Kept, String> {
        let listener = match row.listener.as_str() {
            "loopback" => ListenerId::Loopback,
            l => match l.strip_prefix("session:") {
                Some(sid) => ListenerId::Session(sid.to_owned()),
                None => return Err(format!("listener {l:?}")),
            },
        };
        let chain: Vec<(String, Option<String>)> =
            serde_json::from_str(&row.chain).map_err(|e| format!("chain: {e}"))?;
        let openrouter = match &row.openrouter {
            Some(text) => {
                let o: OpenrouterRestrictions =
                    serde_json::from_str(text).map_err(|e| format!("openrouter: {e}"))?;
                restrictions(&o).map_err(|e| e.message)?.0
            }
            None => None,
        };
        let owner = match (row.owner, row.owner_start) {
            (Some(o), Some(s)) => {
                Some((u32::try_from(o).unwrap_or(0), u64::try_from(s).unwrap_or(0)))
            }
            _ => None,
        };
        match row.class.as_str() {
            "agent" => {}
            // the editor's: loopback only and owned, whatever else the row says (call 15)
            "editor" if listener != ListenerId::Loopback => {
                return Err(format!(
                    "an editor token on listener {:?}: it is good on the loopback listener only",
                    row.listener
                ));
            }
            "editor" if owner.is_none() => {
                return Err("an editor token without an owner".into());
            }
            "editor" => {
                return Ok(Kept {
                    reg: Registration::editor(),
                    owner,
                });
            }
            c => return Err(format!("class {c:?}")),
        }
        Ok(Kept {
            reg: Registration {
                class: Class::Agent,
                job: row.job.clone(),
                task: row.task.clone(),
                agent: row.agent.clone(),
                chain: chain
                    .into_iter()
                    .map(|(provider, model)| Step { provider, model })
                    .collect(),
                budget: row.budget,
                openrouter,
                listener,
            },
            owner,
        })
    }

    /// One request the engine answered: counted.
    fn count(&self, status: u16) {
        self.requests.fetch_add(1, Ordering::Relaxed);
        if status == 0 || status >= 400 {
            self.errors.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Why kept registration K goes: its owner is gone (a dead pid, or another start time), or its session closed.
async fn gone(k: &Kept, sessions: &Sessions) -> Option<String> {
    owner_gone(k.owner).await.or_else(|| closed(k, sessions))
}

/// Why the owner (its pid and start time) is gone, read from /proc on the FS class.
async fn owner_gone(owner: Option<(u32, u64)>) -> Option<String> {
    let (pid, start) = owner?;
    let now = crate::clock::blocking(move |b| {
        i32::try_from(pid)
            .ok()
            .and_then(|p| crate::peer::owner_start(b, p))
    })
    .await
    .ok()
    .flatten();
    (now != Some(start)).then(|| format!("its owner (pid {pid}) is gone"))
}

/// Why K's session is closed, if it is one.
fn closed(k: &Kept, sessions: &Sessions) -> Option<String> {
    match &k.reg.listener {
        ListenerId::Session(sid) if !sessions.is_live(sid) => {
            Some(format!("its session {sid} is closed"))
        }
        _ => None,
    }
}

/// The owner: the params' pid (which must run), else the caller's; with its start time.  None when neither reads.
fn owner_of(
    b: &saman::Blocking,
    owner: Option<u64>,
    peer_pid: Option<i32>,
) -> Result<Option<(u32, u64)>, Error> {
    match owner {
        Some(o) => {
            let pid = i32::try_from(o)
                .ok()
                .filter(|p| *p > 0)
                .ok_or_else(|| invalid("owner", "not a process id"))?;
            let start = crate::peer::owner_start(b, pid)
                .ok_or_else(|| invalid("owner", format!("process {pid} is not running")))?;
            Ok(Some((pid as u32, start)))
        }
        None => Ok(peer_pid
            .filter(|p| *p > 0)
            .and_then(|p| crate::peer::owner_start(b, p).map(|s| (p as u32, s)))),
    }
}

/// A new token: 64 hex from 32 random bytes.
fn token() -> std::io::Result<String> {
    Ok(format!(
        "{}{}",
        runstav::proof::nonce()?,
        runstav::proof::nonce()?
    ))
}

/// Step I of a chain, `[provider, model-or-null]`.
fn step(i: usize, s: Vec<Option<runstav::types::Bounded<String, 128>>>) -> Result<Step, Error> {
    let mut parts = s.into_iter();
    let provider = parts
        .next()
        .flatten()
        .map(|p| p.into_inner())
        .filter(|p| !p.is_empty())
        .ok_or_else(|| invalid(&format!("chain[{i}][0]"), "a step names its provider"))?;
    let model = parts.next().flatten().map(|m| m.into_inner());
    Ok(Step { provider, model })
}

/// The restrictions as the engine applies them (none when nothing is restricted), and those kept as the answer says
/// them (the keys that were given; none when none was).
fn restrictions(
    o: &OpenrouterRestrictions,
) -> Result<(Option<Restrictions>, Option<Value>), Error> {
    let list =
        |l: &Option<runstav::types::Bounded<Vec<runstav::types::Bounded<String, 128>>, 64>>| {
            l.as_ref()
                .map(|v| v.0.iter().map(|s| s.0.clone()).collect::<Vec<_>>())
                .unwrap_or_default()
        };
    let (only, ignore) = (list(&o.only), list(&o.ignore));
    let deny = o.data_collection == Some(DataCollection::Deny);
    let zdr = o.zdr == Some(true);
    let r = Restrictions::new(only.clone(), ignore.clone(), deny, zdr)
        .map_err(|e| invalid("openrouter", e.message().to_string()))?;
    let mut kept = serde_json::Map::new();
    if !only.is_empty() {
        kept.insert("only".into(), json!(only));
    }
    if !ignore.is_empty() {
        kept.insert("ignore".into(), json!(ignore));
    }
    if let Some(dc) = o.data_collection {
        kept.insert("data-collection".into(), json!(dc));
    }
    if zdr {
        kept.insert("zdr".into(), json!(true));
    }
    let kept = (!kept.is_empty()).then_some(Value::Object(kept));
    Ok(((!r.is_empty()).then_some(r), kept))
}

/// A local server's `localhost` as `127.0.0.1`: `localhost` can resolve to `::1` first, and these servers listen on the
/// IPv4 loopback (storage design §12A.3 item 11).
fn loopback_literal(kind: ProviderKind, base: &str) -> std::borrow::Cow<'_, str> {
    if matches!(
        kind,
        ProviderKind::Tei | ProviderKind::Ollama | ProviderKind::Llamacpp
    ) && let Some(rest) = base.strip_prefix("http://localhost")
        && matches!(rest.chars().next(), None | Some(':' | '/'))
    {
        return std::borrow::Cow::Owned(format!("http://127.0.0.1{rest}"));
    }
    std::borrow::Cow::Borrowed(base)
}

/// C as the engine's provider (the URL was checked when it was decoded; it must also be an `http::Uri`).
fn provider(c: &ProviderConfig) -> Result<Provider, String> {
    let base: bifrost::Uri = loopback_literal(c.kind, c.base.as_str())
        .parse()
        .map_err(|e| format!("not a provider's URL: {e}"))?;
    let caps = c.caps.0.iter().fold(Caps::default(), |mut caps, cap| {
        match cap {
            ProviderCap::Chat => caps.chat = true,
            ProviderCap::Fim => caps.fim = true,
            ProviderCap::Embed => caps.embed = true,
        }
        caps
    });
    Ok(Provider {
        id: c.id.as_str().to_owned(),
        kind: match c.kind {
            ProviderKind::Openai => Kind::Openai,
            ProviderKind::Ollama => Kind::Ollama,
            ProviderKind::Llamacpp => Kind::Llamacpp,
            ProviderKind::Tei => Kind::Tei,
            ProviderKind::Anthropic => Kind::Anthropic,
            ProviderKind::Llama => Kind::Llama,
            ProviderKind::Vectors => Kind::Vectors,
        },
        base,
        auth: match c.auth {
            ProviderAuth::Bearer => Auth::Bearer,
            ProviderAuth::XApiKey => Auth::XApiKey,
            ProviderAuth::None => Auth::None,
        },
        wires: bifrost::Wires {
            messages: c.messages,
            responses: c.responses,
        },
        caps,
        price: c.price.map(|p| Price {
            input_per_m: p.input.get(),
            output_per_m: p.output.get(),
        }),
    })
}

/// A registration as `runtime.db` keeps it.
struct Row {
    class: String,
    listener: String,
    job: Option<String>,
    task: Option<String>,
    agent: Option<String>,
    chain: String,
    budget: Option<f64>,
    openrouter: Option<String>,
    owner: Option<i64>,
    owner_start: Option<i64>,
}

async fn insert(
    db: &urdr::Handle,
    hash: &str,
    k: &Kept,
    openrouter: Option<&OpenrouterRestrictions>,
) -> urdr::Result<()> {
    let r = &k.reg;
    let listener = match &r.listener {
        ListenerId::Loopback => "loopback".to_owned(),
        ListenerId::Session(sid) => format!("session:{sid}"),
    };
    let class = match r.class {
        Class::Agent => "agent",
        Class::Editor => "editor",
    };
    let chain: Vec<(&str, Option<&str>)> = r
        .chain
        .iter()
        .map(|s| (s.provider.as_str(), s.model.as_deref()))
        .collect();
    let chain = serde_json::to_string(&chain).expect("a chain serializes");
    let openrouter = openrouter.map(|o| serde_json::to_string(o).expect("restrictions serialize"));
    let (owner, owner_start) = match k.owner {
        Some((pid, start)) => (
            Some(i64::from(pid)),
            Some(i64::try_from(start).unwrap_or(i64::MAX)),
        ),
        None => (None, None),
    };
    let (hash, job, task, agent, budget) = (
        hash.to_owned(),
        r.job.clone(),
        r.task.clone(),
        r.agent.clone(),
        r.budget,
    );
    db.write(move |c| {
        c.execute(
            "insert or replace into registration(hash, class, listener, job, task, agent, chain, budget, \
             openrouter, owner, owner_start, at) values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            (
                hash,
                class,
                listener,
                job,
                task,
                agent,
                chain,
                budget,
                openrouter,
                owner,
                owner_start,
                now(),
            ),
        )?;
        Ok(())
    })
    .await
}

async fn delete(db: &urdr::Handle, hash: &str) {
    let h = hash.to_owned();
    if let Err(e) = db
        .write(move |c| Ok(c.execute("delete from registration where hash = ?1", [h])?))
        .await
    {
        tracing::warn!("cannot remove a registration from runtime.db: {e}");
    }
}

async fn rows(db: &urdr::Handle) -> urdr::Result<Vec<(String, Row)>> {
    db.read(|c| {
        let mut st = c.prepare(
            "select hash, class, listener, job, task, agent, chain, budget, openrouter, owner, owner_start \
             from registration order by at",
        )?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    Row {
                        class: r.get(1)?,
                        listener: r.get(2)?,
                        job: r.get(3)?,
                        task: r.get(4)?,
                        agent: r.get(5)?,
                        chain: r.get(6)?,
                        budget: r.get(7)?,
                        openrouter: r.get(8)?,
                        owner: r.get(9)?,
                        owner_start: r.get(10)?,
                    },
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })
    .await
}

pub(crate) use vitni::kv::{kv_get, kv_set};

/// The engine's events to FRONT's subscribers, until the gateway is gone.
pub async fn run_events(mut events: mpsc::UnboundedReceiver<GatewayEvent>, front: Arc<Front>) {
    while let Some(e) = events.recv().await {
        match e {
            GatewayEvent::Request(row) => {
                front.gate.count(row.status);
                front.broadcast(
                    "request",
                    json!({
                        "job": row.job, "task": row.task, "agent": row.agent, "provider": row.provider,
                        "model": row.model, "input": row.input, "output": row.output, "cost": row.cost,
                        "status": row.status,
                    }),
                );
            }
            GatewayEvent::Fallback {
                agent,
                from,
                to,
                why,
            } => {
                front.gate.fallbacks.fetch_add(1, Ordering::Relaxed);
                front.broadcast(
                    "fallback",
                    json!({"agent": agent, "from": from, "to": to, "why": why}),
                );
            }
            GatewayEvent::Budget { job, spent, budget } => {
                front.broadcast(
                    "budget",
                    json!({"job": job, "spent": spent, "budget": budget}),
                );
            }
            GatewayEvent::NeedKeys { providers } => {
                front.broadcast("gateway/need-keys", json!({"providers": providers}));
            }
            GatewayEvent::ToolResultsCleared { session } => {
                crate::workbench::tool_results_cleared(&front.mcp, &session).await;
                // the session's turn core counts the clear cycles; a session with no process has none to count
                if let Ok(s) = front.core.agents.find_process(&session) {
                    s.tool_results_cleared();
                }
            }
            GatewayEvent::ContextInput {
                session,
                tokens,
                trigger,
            } => {
                if let Ok(s) = front.core.agents.find_process(&session) {
                    s.context_input(tokens, trigger);
                }
            }
        }
    }
}

/// Prune the registrations of gone owners and closed sessions, for as long as the hub serves: at the end of a
/// registration's owner process (its pidfd) and at the end of a session, never on an interval.
pub async fn watch(front: Arc<Front>) {
    let Some(mut feed) = front.gate.take_feed() else {
        return;
    };
    let (gone_tx, mut gone_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    // one wait for each owner, owned by this loop: its end ends them
    let waits = crate::clock::Shots::unowned();
    loop {
        tokio::select! {
            seen = feed.recv() => match seen {
                None => return,
                Some(Seen::Owner(pid, start)) => {
                    let Ok(pid) = i32::try_from(pid) else { continue };
                    let gone = gone_tx.clone();
                    waits.spawn("gateway:owner", async move {
                        if let Err(e) = draugr::exit::ended(pid, Some(start)).await {
                            tracing::warn!(pid, "a registration's owner cannot be watched: {e}");
                            return;
                        }
                        if gone.send(()).is_err() {
                            tracing::debug!("the gateway's owner watch ended");
                        }
                    });
                }
                Some(Seen::SessionEnded) => front.gate.prune(&front.mcp).await,
            },
            Some(()) = gone_rx.recv() => front.gate.prune(&front.mcp).await,
        }
    }
}

#[cfg(test)]
mod embed_tests;
#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatch::Caller;
    use crate::store::WorkDb;
    use runstav::proof::Cap;
    use runstav::registry::{self, Class as WireClass};
    use std::path::Path;

    struct Hub {
        dir: tempfile::TempDir,
        front: Front,
        coord: CoordDb,
        _store: urdr::Store,
    }

    /// A front with runtime.db and work.db (schema 7, made by the writer's opening rule), its gateway listening.
    async fn hub() -> Hub {
        let h = unopened().await;
        h.front.gate.listen(None, &h.front.tree).await.unwrap();
        h.front.gate.set_hardened(Ok(())); // as `serve` does once `harden` succeeded
        h
    }

    /// [`hub`] before its gateway listens.
    async fn unopened() -> Hub {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().to_path_buf();
        let (coord, opened) = crate::clock::blocking(move |b| {
            (
                CoordDb::spawn(b, at.join("work.db")),
                crate::runtime_db::open(b, &at),
            )
        })
        .await
        .unwrap();
        // the opening rule has run once a request is served: the file is there for the raw seeds below
        coord.read(|_| Ok(())).await.unwrap();
        let (store, db) = opened.unwrap();
        let socket = dir.path().join("hub-x.sock");
        let front = Front::new(
            Cap::generate().unwrap(),
            socket.clone(),
            WorkDb::spawn(dir.path().join("work.db")).unwrap(),
            coord.clone(),
        );
        front.start_owners();
        let env = runstav::paths::Env::new(&[("TMPDIR", dir.path().to_str().unwrap())], front.uid);
        front.mcp.open_store(env, socket, db.clone());
        front.gate.open_store(db);
        Hub {
            dir,
            front,
            coord,
            _store: store,
        }
    }

    /// METHOD's params V, as the registry decodes them (its checks), typed.
    fn decoded<T: serde::de::DeserializeOwned>(method: &str, v: Value) -> T {
        assert!(
            (registry::find(method).unwrap().decode)(&v).is_ok(),
            "{method} {v}"
        );
        runstav::decode::typed::<T>(&v).unwrap().0
    }

    /// The table: `local` (keyless, Messages), `keyed` (bearer, Messages), `chat` (keyless, no Messages).
    async fn table(g: &Gate) {
        let t: Vec<ProviderConfig> = serde_json::from_value(json!([
            {"id": "local", "kind": "anthropic", "base": "http://127.0.0.1:9", "auth": "none",
             "messages": true, "caps": ["chat"]},
            {"id": "keyed", "kind": "anthropic", "base": "https://api.example.com", "auth": "x-api-key",
             "messages": true, "caps": ["chat"]},
            {"id": "chat", "kind": "openai", "base": "http://127.0.0.1:8", "auth": "none",
             "messages": false, "caps": ["chat"]}]))
        .unwrap();
        g.apply(&t).unwrap();
    }

    fn register_params(v: Value) -> RegisterParams {
        decoded("gateway/register", v)
    }

    /// The rows of `select COLUMNS from TABLE_AND_REST` in runtime.db, each as a JSON array (SQLite's `json_array`).
    fn rows_of(dir: &Path, sql: &str) -> Vec<Vec<Value>> {
        let (columns, rest) = sql
            .strip_prefix("select ")
            .and_then(|s| s.split_once(" from "))
            .expect("select COLUMNS from …");
        let columns = if columns == "*" {
            "hash, class, listener, job, task, agent, chain, budget, openrouter, owner, owner_start, at"
        } else {
            columns
        };
        let c = urdr::open_readonly(&dir.join("runtime.db")).unwrap();
        let mut st = c
            .prepare(&format!("select json_array({columns}) from {rest}"))
            .unwrap();
        st.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|row| serde_json::from_str(&row.unwrap()).unwrap())
            .collect()
    }

    #[test]
    fn the_row_is_written_before_the_answer() {
        saman::block_on_current(async move {
            let h = hub().await;
            let g = &h.front.gate;
            table(g).await;
            let me = std::process::id();
            let r = g
                .register(
                    register_params(
                        json!({"chain": [["local", "m"]], "job": "j1", "agent": "agent-1",
                                       "budget": 2, "owner": me}),
                    ),
                    None,
                    &h.front.mcp,
                )
                .await
                .unwrap();
            assert_eq!(r.token.len(), 64);
            assert_eq!(
                r.url.as_deref(),
                Some(format!("http://127.0.0.1:{}", g.status().port.unwrap()).as_str())
            );
            // the moment the answer is there, the row is: its hash, never the token
            let rows = rows_of(
                h.dir.path(),
                "select hash, class, listener, job, agent, chain, budget, owner from registration",
            );
            assert_eq!(
                rows,
                vec![vec![
                    json!(token_hash(r.token.as_bytes())),
                    json!("agent"),
                    json!("loopback"),
                    json!("j1"),
                    json!("agent-1"),
                    json!(r#"[["local","m"]]"#),
                    json!(2.0),
                    json!(me),
                ]]
            );
            let all = rows_of(h.dir.path(), "select * from registration");
            assert!(
                !format!("{all:?}").contains(&r.token),
                "the token is kept nowhere"
            );
            assert_eq!(g.status().registrations, 1);
            // unregistered: gone from both
            assert!(g.unregister(&r.token).await.unwrap());
            assert!(rows_of(h.dir.path(), "select hash from registration").is_empty());
            assert_eq!(g.status().registrations, 0);
            h.front.end_now().await;
        })
    }

    #[test]
    fn budget_from_the_job_when_absent() {
        saman::block_on_current(async move {
            let h = hub().await;
            let g = &h.front.gate;
            table(g).await;
            urdr::open_fixture(&h.dir.path().join("work.db"))
            .unwrap()
            .execute_batch(
                r#"insert into job(id, title, status, created, data) values ('j1', 't', 'running', 1, '{"budget": 2.5}');
                   insert into job(id, title, status, created) values ('j2', 't', 'running', 1);"#,
            )
            .unwrap();
            let reg = |job: &str| register_params(json!({"chain": [["local", null]], "job": job}));
            let budgets =
                |dir: &Path| rows_of(dir, "select job, budget from registration order by job");
            g.register(reg("j1"), None, &h.front.mcp).await.unwrap();
            g.register(reg("j2"), None, &h.front.mcp).await.unwrap();
            // the params' budget wins over the job's
            g.register(
                register_params(json!({"chain": [["local", null]], "job": "j1", "budget": 0.5})),
                None,
                &h.front.mcp,
            )
            .await
            .unwrap();
            let mut got = budgets(h.dir.path());
            got.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
            assert_eq!(
                got,
                vec![
                    vec![json!("j1"), json!(0.5)],
                    vec![json!("j1"), json!(2.5)],
                    vec![json!("j2"), Value::Null],
                ]
            );
            h.front.end_now().await;
        })
    }

    #[test]
    fn set_budget_updates_every_registration_of_the_job() {
        saman::block_on_current(async move {
            let h = hub().await;
            let g = &h.front.gate;
            table(g).await;
            for job in ["j1", "j1", "j2"] {
                g.register(
                    register_params(json!({"chain": [["local", null]], "job": job, "budget": 1})),
                    None,
                    &h.front.mcp,
                )
                .await
                .unwrap();
            }
            let p: SetBudgetParams =
                decoded("gateway/set-budget", json!({"job": "j1", "budget": 7}));
            assert!(g.set_budget(p).await.unwrap());
            let mut got = rows_of(h.dir.path(), "select job, budget from registration");
            got.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
            assert_eq!(
                got,
                vec![
                    vec![json!("j1"), json!(7.0)],
                    vec![json!("j1"), json!(7.0)],
                    vec![json!("j2"), json!(1.0)],
                ]
            );
            // in memory too: what the engine admits by
            let memory: Vec<Option<f64>> = read(&g.regs.0)
                .values()
                .filter(|k| k.reg.job.as_deref() == Some("j1"))
                .map(|k| k.reg.budget)
                .collect();
            assert_eq!(memory, vec![Some(7.0), Some(7.0)]);
            h.front.end_now().await;
        })
    }

    // [E] events: the watch, not a look on a clock, drops a registration the moment its owner ends: the registration
    // stays while the owner runs, and goes after the owner's end with no prune called
    #[test]
    fn the_watch_drops_a_registration_when_its_owner_ends() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let h = hub().await;
                // the watch takes the front as an Arc: the rest of the hub's parts stay alive in `_keep`
                let Hub {
                    dir,
                    front,
                    coord,
                    _store,
                } = h;
                let _keep = (dir, coord, _store);
                let front = Arc::new(front);
                let g = &front.gate;
                table(g).await;
                let mut child = crate::proc::Command::new("sleep")
                    .arg("600")
                    .spawn(
                        b,
                        crate::proc::Io::Inherit,
                        crate::proc::Io::Inherit,
                        crate::proc::Io::Inherit,
                    )
                    .unwrap();
                crate::clock::spawn("gateway:watch-test", watch(front.clone()));
                g.register(
                    register_params(json!({"chain": [["local", null]], "owner": child.id()})),
                    None,
                    &front.mcp,
                )
                .await
                .unwrap();
                assert_eq!(g.status().registrations, 1);
                for _ in 0..50 {
                    tokio::task::yield_now().await;
                }
                assert_eq!(
                    g.status().registrations,
                    1,
                    "its owner runs: the watch keeps it"
                );
                child.kill().unwrap();
                child.wait().unwrap();
                stund::real::timeout(std::time::Duration::from_secs(20), async {
                    while g.status().registrations != 0 {
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .expect("the owner's end is the event that drops it");
                front.end_now().await;
            })
        })
        .unwrap();
    }

    #[test]
    fn a_reused_owner_pid_prunes() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let h = hub().await;
                let g = &h.front.gate;
                table(g).await;
                let me = std::process::id();
                g.register(
                    register_params(json!({"chain": [["local", null]], "owner": me})),
                    None,
                    &h.front.mcp,
                )
                .await
                .unwrap();
                g.prune(&h.front.mcp).await;
                assert_eq!(g.status().registrations, 1, "its owner lives");
                // the pid is the same, its start time another: another process
                for k in write(&g.regs.0).values_mut() {
                    let (pid, start) = k.owner.unwrap();
                    k.owner = Some((pid, start + 1));
                }
                g.prune(&h.front.mcp).await;
                assert_eq!(g.status().registrations, 0);
                assert!(rows_of(h.dir.path(), "select hash from registration").is_empty());
                // and at start: a row whose owner is another process is dropped, one of a live owner kept
                let mine = crate::peer::owner_start(b, me as i32).unwrap();
                let db = g.db().unwrap().clone();
                db.write(move |c| {
                    c.execute_batch(&format!(
                "insert into registration(hash, listener, chain, owner, owner_start, at) values \
                 ('a', 'loopback', '[[\"local\",null]]', {me}, {mine}, 1), \
                 ('b', 'loopback', '[[\"local\",null]]', {me}, {}, 1), \
                 ('c', 'loopback', '[[\"local\",null]]', null, null, 1)",
                mine + 1
            ))?;
                    Ok(())
                })
                .await
                .unwrap();
                g.restore(&h.front.mcp).await;
                assert_eq!(
                    rows_of(h.dir.path(), "select hash from registration order by hash"),
                    vec![vec![json!("a")], vec![json!("c")]],
                    "an owner-less one stays until unregistered"
                );
                assert_eq!(g.status().registrations, 2);
                h.front.end_now().await;
            })
        })
        .unwrap();
    }

    /// Pattern D (the squatter holds the port before the hub listens: nothing races).  The kept port is taken at start:
    /// the hub listens on another, and the tokens issued for the old one (the editor's, a loopback agent's) are
    /// dropped, so a process squatting it collects only dead tokens; their holders ask again.
    #[test]
    fn a_moved_port_drops_the_tokens_issued_for_the_old_one() {
        saman::entry(|b| {
        saman::block_on_current(async move {
            let h = unopened().await;
            let g = &h.front.gate;
            let squatter = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let old = squatter.local_addr().unwrap().port();
            let db = g.db().unwrap().clone();
            kv_set(&db, KV_PORT, &old.to_string()).await;
            let me = me();
            let mine = crate::peer::owner_start(b, me).unwrap();
            db.write(move |c| {
            c.execute_batch(&format!(
                "insert into registration(hash, class, listener, chain, owner, owner_start, at) values \
                 ('e', 'editor', 'loopback', '[]', {me}, {mine}, 1), \
                 ('a', 'agent', 'loopback', '[[\"local\",null]]', {me}, {mine}, 1)"
            ))?;
            Ok(())
        })
        .await
        .unwrap();
            g.listen(None, &h.front.tree).await.unwrap();
            let now = g.status().port.unwrap();
            assert_ne!(now, u64::from(old));
            assert_eq!(kv_get(&db, KV_PORT).await, Some(now.to_string()));
            g.restore(&h.front.mcp).await;
            assert_eq!(
                rows_of(h.dir.path(), "select hash from registration"),
                Vec::<Vec<Value>>::new(),
                "a token issued for port {old} outlived the move"
            );
            assert_eq!(g.status().registrations, 0);
            drop(squatter);
            h.front.end_now().await;
        })
    }).unwrap();
    }

    #[test]
    fn no_usable_step_is_refused_with_each_reason() {
        saman::block_on_current(async move {
            let h = hub().await;
            let g = &h.front.gate;
            table(g).await;
            let e = g
                .register(
                    register_params(
                        json!({"chain": [["nowhere", null], ["chat", "m"], ["keyed", null]]}),
                    ),
                    None,
                    &h.front.mcp,
                )
                .await
                .unwrap_err();
            assert_eq!(
                (e.code, e.path.as_deref(), e.message.as_str()),
                (
                    ErrorCode::InvalidParams,
                    Some("chain"),
                    "no step of the chain can be used: nowhere: not configured; chat: the gateway cannot carry it; \
                 keyed: no key"
                )
            );
            assert!(rows_of(h.dir.path(), "select hash from registration").is_empty());
            assert_eq!(g.status().registrations, 0);
            // one usable step is enough
            g.register(
                register_params(json!({"chain": [["nowhere", null], ["local", null]]})),
                None,
                &h.front.mcp,
            )
            .await
            .unwrap();
            h.front.end_now().await;
        })
    }

    #[test]
    fn missing_keys_only_says_how_without_the_false_advice() {
        saman::block_on_current(async move {
            let h = hub().await;
            let g = &h.front.gate;
            table(g).await;
            let e = g
                .register(
                    register_params(json!({"chain": [["keyed", null]]})),
                    None,
                    &h.front.mcp,
                )
                .await
                .unwrap_err();
            assert_eq!(
                (e.path.as_deref(), e.message.as_str()),
                (
                    Some("chain"),
                    "No key for keyed in the drgnx hub: an editor hands its keys over when it connects"
                )
            );
            assert!(!e.message.contains("drgnx hub start"));
            // the registration's own keys go to memory first, and then it is usable
            let r = g
                .register(
                    register_params(
                        json!({"chain": [["keyed", null]], "keys": {"keyed": "canary-key-1"}}),
                    ),
                    None,
                    &h.front.mcp,
                )
                .await
                .unwrap();
            assert_eq!(g.status().keys_held, vec!["keyed".to_string()]);
            let all = rows_of(h.dir.path(), "select * from registration");
            assert!(
                !format!("{all:?}").contains("canary-key-1"),
                "no key in runtime.db"
            );
            assert!(!r.token.is_empty());
            h.front.end_now().await;
        })
    }

    /// The status of one `POST PATH` with TOKEN over S (Host: HOST), the connection closed after.
    async fn status_over<S>(mut s: S, host: &str, token: &str, path: &str) -> u16
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let req = format!(
            "POST {path} HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token}\r\n\
             Content-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        );
        s.write_all(req.as_bytes()).await.unwrap();
        let mut answer = Vec::new();
        stund::real::timeout(
            std::time::Duration::from_secs(20),
            s.read_to_end(&mut answer),
        )
        .await
        .expect("the gateway answers")
        .unwrap();
        let text = String::from_utf8_lossy(&answer);
        text.split(' ')
            .nth(1)
            .and_then(|n| n.parse().ok())
            .unwrap_or_else(|| panic!("no status line: {text}"))
    }

    fn me() -> i32 {
        std::process::id() as i32
    }

    #[test]
    fn an_editor_token_is_loopback_only() {
        saman::block_on_current(async move {
            let h = hub().await;
            let g = &h.front.gate;
            table(g).await;
            let t = g.editor_token(Some(me())).await.unwrap();
            let port = g.status().port.unwrap();
            assert_eq!(t.url, format!("http://127.0.0.1:{port}"));
            assert_eq!(
                g.regs
                    .find(&token_hash(t.token.expose().as_bytes()))
                    .map(|r| r.listener),
                Some(ListenerId::Loopback)
            );
            // a live session with its own gateway.sock (an agent's registration bound it)
            let p: runstav::methods::mcp::SessionParams =
                decoded("mcp/session", json!({"agent": "s-1", "owner": me()}));
            let sid = h.front.mcp.open(p).await.unwrap().sid;
            let agent = g
                .register(
                    register_params(json!({"chain": [["local", null]], "sid": sid.as_str()})),
                    None,
                    &h.front.mcp,
                )
                .await
                .unwrap();
            let sock = agent.socket.unwrap();
            // the editor's token: not on the session's socket, on the loopback listener its own path (admitted: the
            // keyless provider at 127.0.0.1:8 does not answer, so 502)
            let path = "/p/chat/chat/completions";
            let unix = || async { tokio::net::UnixStream::connect(&sock).await.unwrap() };
            assert_eq!(
                status_over(unix().await, "localhost", t.token.expose(), path).await,
                401
            );
            let tcp = || async {
                tokio::net::TcpStream::connect(("127.0.0.1", port as u16))
                    .await
                    .unwrap()
            };
            let host = format!("127.0.0.1:{port}");
            assert_eq!(
                status_over(tcp().await, &host, t.token.expose(), path).await,
                502
            );
            // and the agent's token never reaches /p/…
            assert_eq!(
                status_over(unix().await, "localhost", &agent.token, path).await,
                404
            );
            // a kept editor row bound to a session is dropped at start, not admitted
            let db = g.db().unwrap().clone();
            let sid2 = sid.as_str().to_owned();
            db.write(move |c| {
                c.execute(
                    "update registration set listener = ?1 where class = 'editor'",
                    [format!("session:{sid2}")],
                )?;
                Ok(())
            })
            .await
            .unwrap();
            write(&g.regs.0).clear();
            g.restore(&h.front.mcp).await;
            assert!(
                g.regs
                    .find(&token_hash(t.token.expose().as_bytes()))
                    .is_none()
            );
            assert_eq!(
                rows_of(h.dir.path(), "select class from registration"),
                vec![vec![json!("agent")]]
            );
            h.front.end_now().await;
        })
    }

    #[test]
    fn a_second_editor_token_replaces_the_first() {
        saman::entry(|b2| {
            saman::block_on_current(async move {
                let h = hub().await;
                let g = &h.front.gate;
                let first = g.editor_token(Some(me())).await.unwrap();
                // another process's editor token is its own
                let mut other = crate::proc::Command::new("sleep")
                    .arg("60")
                    .spawn(
                        b2,
                        crate::proc::Io::Inherit,
                        crate::proc::Io::Inherit,
                        crate::proc::Io::Inherit,
                    )
                    .unwrap();
                let theirs = g.editor_token(Some(other.id() as i32)).await.unwrap();
                let second = g.editor_token(Some(me())).await.unwrap();
                assert_ne!(first.token.expose(), second.token.expose());
                assert!(
                    g.regs
                        .find(&token_hash(first.token.expose().as_bytes()))
                        .is_none()
                );
                assert!(
                    g.regs
                        .find(&token_hash(second.token.expose().as_bytes()))
                        .is_some()
                );
                assert!(
                    g.regs
                        .find(&token_hash(theirs.token.expose().as_bytes()))
                        .is_some()
                );
                let mut hashes = rows_of(
                    h.dir.path(),
                    "select hash from registration where class = 'editor'",
                );
                hashes.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
                let mut want = vec![
                    vec![json!(token_hash(second.token.expose().as_bytes()))],
                    vec![json!(token_hash(theirs.token.expose().as_bytes()))],
                ];
                want.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
                assert_eq!(hashes, want, "one row per owner");
                // pruned with its owner
                other.kill().unwrap();
                other.wait().unwrap();
                g.prune(&h.front.mcp).await;
                assert!(
                    g.regs
                        .find(&token_hash(theirs.token.expose().as_bytes()))
                        .is_none()
                );
                assert_eq!(g.status().registrations, 1);
                // a caller whose process cannot be read gets none
                let e = g.editor_token(None).await.unwrap_err();
                assert_eq!(e.code, ErrorCode::NotAllowed);
                h.front.end_now().await;
            })
        })
        .unwrap();
    }

    #[test]
    fn editor_rows_carry_no_chain_budget_or_restrictions() {
        saman::block_on_current(async move {
            let h = hub().await;
            let g = &h.front.gate;
            let t = g.editor_token(Some(me())).await.unwrap();
            let hash = token_hash(t.token.expose().as_bytes());
            assert_eq!(g.regs.find(&hash), Some(Registration::editor()));
            assert_eq!(
                rows_of(
                    h.dir.path(),
                    "select class, listener, job, task, agent, chain, budget, openrouter, owner from registration"
                ),
                vec![vec![
                    json!("editor"),
                    json!("loopback"),
                    Value::Null,
                    Value::Null,
                    json!("editor"),
                    json!("[]"),
                    Value::Null,
                    Value::Null,
                    json!(me()),
                ]]
            );
            // a row that says more is read back as the editor's all the same, and a budget never reaches it
            let db = g.db().unwrap().clone();
            db.write(|c| {
                c.execute_batch(
                "update registration set job = 'j1', chain = '[[\"keyed\",\"m\"]]', budget = 1, \
                 openrouter = '{\"zdr\": true}' where class = 'editor'",
            )?;
                Ok(())
            })
            .await
            .unwrap();
            write(&g.regs.0).clear();
            g.restore(&h.front.mcp).await;
            assert_eq!(g.regs.find(&hash), Some(Registration::editor()));
            let p: SetBudgetParams =
                decoded("gateway/set-budget", json!({"job": "j1", "budget": 7}));
            g.set_budget(p).await.unwrap();
            assert_eq!(g.regs.find(&hash).and_then(|r| r.budget), None);
            // an editor row without an owner is dropped
            db.write(|c| {
                c.execute_batch("update registration set owner = null, owner_start = null")?;
                Ok(())
            })
            .await
            .unwrap();
            write(&g.regs.0).clear();
            g.restore(&h.front.mcp).await;
            assert!(g.regs.find(&hash).is_none());
            assert!(rows_of(h.dir.path(), "select hash from registration").is_empty());
            h.front.end_now().await;
        })
    }

    /// The hub's own embedders' token forwards like an editor's, but it is no one's registration: `status` does not
    /// count it, so once a gone owner's registration is pruned the count is 0 whether or not the embed tick (every 2 s,
    /// with the preset `tei` provider) made the token first.
    #[test]
    fn the_hubs_embed_token_is_not_a_registration() {
        saman::block_on_current(async move {
            let h = hub().await;
            let g = &h.front.gate;
            let t: Vec<ProviderConfig> = serde_json::from_value(json!([
                {"id": "tei", "kind": "tei", "base": "http://127.0.0.1:9", "auth": "none",
                 "messages": false, "caps": ["embed"]}]))
            .unwrap();
            g.apply(&t).unwrap();
            let chain = [crate::settings::ChainStep {
                provider: "tei".into(),
                model: None,
            }];
            assert_eq!(g.embedders(&chain).unwrap().len(), 1);
            assert_eq!(g.embedders(&chain).unwrap().len(), 1);
            assert_eq!(read(&g.regs.0).len(), 1, "the one token forwards");
            assert_eq!(g.status().registrations, 0);
            h.front.end_now().await;
        })
    }

    /// Review m2: a hub whose hardening failed refuses a registration that carries keys, takes none of them, and
    /// says why; a registration without keys is not affected.  A gate no one hardened refuses too (fail closed).
    #[test]
    fn an_unhardened_hub_refuses_a_keyed_registration() {
        saman::block_on_current(async move {
            let h = hub().await;
            let g = &h.front.gate;
            table(g).await;
            g.set_hardened(Err(villa::Error::unavailable(
                "cannot make the hub not dumpable: EPERM",
            )));
            let e = g
                .register(
                    register_params(
                        json!({"chain": [["keyed", null]], "keys": {"keyed": "canary-key-m2"}}),
                    ),
                    None,
                    &h.front.mcp,
                )
                .await
                .unwrap_err();
            assert_eq!(
                (e.code, e.path.as_deref(), e.message.as_str()),
                (
                    ErrorCode::NotAllowed,
                    Some("keys"),
                    "this hub cannot protect keys: cannot make the hub not dumpable: EPERM"
                )
            );
            assert!(g.status().keys_held.is_empty());
            assert!(rows_of(h.dir.path(), "select hash from registration").is_empty());
            assert!(
                g.register(
                    register_params(json!({"chain": [["local", null]]})),
                    None,
                    &h.front.mcp
                )
                .await
                .is_ok()
            );
            assert!(Gate::new(g.coord.clone()).protects_keys().is_err());
            h.front.end_now().await;
        })
    }

    #[test]
    fn keys_held_is_ids_only() {
        saman::block_on_current(async move {
            let h = hub().await;
            let g = &h.front.gate;
            assert!(g.keys_held().providers.is_empty());
            let keys: runstav::methods::gateway::KeysParams = decoded(
                "gateway/keys",
                json!({"keys": {"openrouter": "canary-key-7", "anthropic": "canary-key-8"}}),
            );
            g.take_keys(keys.keys);
            let held = g.keys_held();
            let ids: Vec<&str> = held.providers.iter().map(Id::as_str).collect();
            assert_eq!(ids, ["anthropic", "openrouter"]);
            let text = serde_json::to_string(&held).unwrap();
            assert_eq!(text, r#"{"providers":["anthropic","openrouter"]}"#);
            assert!(!text.contains("canary"));
            // the answer passes the registry's check of gateway/keys-held's result
            let m = registry::find("gateway/keys-held").unwrap();
            assert_eq!((m.check_result)(&json!(held)).unwrap(), json!(held));
            h.front.end_now().await;
        })
    }

    /// A `vectors` provider's token that arrives after a project opened (the editor hands keys over when it connects,
    /// which can be later), is replaced, or is revoked changes what an open project was built from, so it is opened
    /// again with the remote source in (or out) at once, not at the next hub restart. Another provider's key does not.
    #[test]
    fn a_late_changed_or_revoked_token_changes_the_vectors_stamp() {
        saman::block_on_current(async move {
            let h = hub().await;
            let g = &h.front.gate;
            let t: Vec<ProviderConfig> = serde_json::from_value(json!([
                {"id": "desk", "kind": "vectors", "base": "http://127.0.0.1:7", "auth": "bearer",
                 "messages": false, "caps": ["embed"]}]))
            .unwrap();
            g.apply(&t).unwrap();
            let keys = |v: Value| -> runstav::types::ProviderKeys {
                decoded::<runstav::methods::gateway::KeysParams>(
                    "gateway/keys",
                    json!({ "keys": v }),
                )
                .keys
            };
            let none = g.vectors_stamp();
            assert_eq!(none.len(), 1, "{none:?}");
            g.take_keys(keys(json!({"desk": "canary-token-1"})));
            let late = g.vectors_stamp();
            assert_ne!(none, late, "a token handed over after the open");
            g.take_keys(keys(json!({"desk": "canary-token-2"})));
            let changed = g.vectors_stamp();
            assert_ne!(late, changed, "a changed token");
            g.take_keys(keys(json!({"openrouter": "canary-token-3"})));
            assert_eq!(changed, g.vectors_stamp(), "another provider's key");
            assert!(g.revoke_key("desk"));
            assert_ne!(changed, g.vectors_stamp(), "a revoked token");
            let text = format!("{none:?}{late:?}{changed:?}");
            assert!(!text.contains("canary"), "never the token: {text}");
            h.front.end_now().await;
        })
    }

    #[test]
    fn a_revoked_key_is_forgotten_and_the_others_stay() {
        saman::block_on_current(async move {
            let h = hub().await;
            let g = &h.front.gate;
            let keys: runstav::methods::gateway::KeysParams = decoded(
                "gateway/keys",
                json!({"keys": {"openrouter": "canary-key-1", "anthropic": "canary-key-2"}}),
            );
            g.take_keys(keys.keys);
            assert!(g.revoke_key("openrouter"));
            let ids: Vec<String> = g
                .keys_held()
                .providers
                .iter()
                .map(|i| i.as_str().to_owned())
                .collect();
            assert_eq!(ids, ["anthropic"]);
            assert!(read(&g.keys).get("openrouter").is_none());
            assert!(read(&g.keys).get("anthropic").is_some());
            // once; and a provider never held is no error, only false
            assert!(!g.revoke_key("openrouter"));
            assert!(!g.revoke_key("never-held"));
            // the method's params and answer go through the registry
            let m = registry::find("gateway/revoke-key").expect("registered");
            assert!((m.check_result)(&json!(true)).is_ok());
            h.front.end_now().await;
        })
    }

    #[test]
    fn a_clear_text_keyed_provider_is_applied_with_a_warning() {
        saman::block_on_current(async move {
            let h = hub().await;
            let g = &h.front.gate;
            let t: Vec<ProviderConfig> = serde_json::from_value(json!([
            {"id": "lan", "kind": "openai", "base": "http://192.0.2.10:8080", "auth": "bearer",
             "messages": false, "caps": ["chat"]},
            {"id": "lan-free", "kind": "ollama", "base": "http://192.0.2.11:11434", "auth": "none",
             "messages": false, "caps": ["chat"]},
            {"id": "local", "kind": "ollama", "base": "http://127.0.0.1:11434", "auth": "bearer",
             "messages": false, "caps": ["chat"]}]))
            .unwrap();
            let warnings = g.apply(&t).unwrap();
            assert_eq!(
                warnings,
                vec![ProviderWarning {
                    provider: "lan".into(),
                    text: "lan's key travels in clear text over http://192.0.2.10; use https"
                        .into()
                }]
            );
            assert_eq!(g.status().providers, 3);
            assert_eq!(g.status().warnings.len(), 1);
            h.front.end_now().await;
        })
    }

    #[test]
    fn an_agents_spend_is_its_own_jobs() {
        saman::block_on_current(async move {
            let h = hub().await;
            let g = &h.front.gate;
            // the rows the engine records, through the ledger
            let ledger = WorkLedger(h.coord.clone(), None);
            for (job, agent, input, output, cost) in
                [("j1", "agent-1", 10, 2, 0.5), ("j2", "agent-2", 7, 1, 0.25)]
            {
                ledger
                    .record(SpendRow {
                        job: Some(job.into()),
                        task: Some(format!("{job}#1")),
                        agent: Some(agent.into()),
                        provider: "p".into(),
                        model: Some("m".into()),
                        input,
                        output,
                        cost,
                        status: 200,
                    })
                    .await;
            }
            // each row carries the tx that wrote it: the hub's, as the gateway
            let by: Vec<(String, String, String, String)> = h
                .coord
                .read(|c| {
                    let mut st = c.prepare(
                    "select s.job, t.actor, t.class, t.tool from spend s join tx t on t.id = s.tx \
                     order by s.job",
                )?;
                    let rows = st
                        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok(rows)
                })
                .await
                .unwrap();
            let hub_tx = |job: &str| {
                (
                    job.to_string(),
                    "hub".to_string(),
                    "system".to_string(),
                    "gateway".to_string(),
                )
            };
            assert_eq!(by, vec![hub_tx("j1"), hub_tx("j2")]);
            let caller = |class, job: Option<&str>| Caller {
                class,
                sid: None,
                job: job.map(str::to_owned),
                conn_id: 1,
            };
            let p = |v: Value| -> SpendParams { decoded("spend", v) };
            let all = g
                .spend(&caller(WireClass::User, None), p(json!({})))
                .await
                .unwrap();
            assert_eq!((all.input, all.requests), (17, 2));
            let own = g
                .spend(&caller(WireClass::Agent, Some("j1")), p(json!({})))
                .await
                .unwrap();
            assert_eq!(
                (own.input, own.output, own.cost, own.requests),
                (10, 2, 0.5, 1)
            );
            let e = g
                .spend(
                    &caller(WireClass::Agent, Some("j1")),
                    p(json!({"job": "j2"})),
                )
                .await
                .unwrap_err();
            assert_eq!(e.code, ErrorCode::NotAllowed);
            h.front.end_now().await;
        })
    }
}
