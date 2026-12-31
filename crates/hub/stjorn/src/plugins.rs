//! Plugins in the hub (`docs/guide/plugins.md`, `docs/develop/plugins.md`): which are installed, which the user
//! approved and with which files, which run for a project, and the approval cards.
//!
//! - Installing is the CLI's ([`install`], `ratatoskr plugins install PATH`): it copies a folder into
//!   `<data>/plugins/NAME/`. The hub reads that folder with `brokkr::scan` at start and at every `plugins/list`
//!   ([`Plugins::sync`]); nothing else makes a plugin known.
//! - Approval is a row of `decisions.db` (`vitni::decisions_db`, kind `approval`, a source store an update never makes
//!   again): the hash the user was shown ([`Plugins::approve`]), kept with the manifest's whole reach. `runtime.db`'s
//!   `plugin` table holds only the hash of the files on disk. A plugin whose files hash differently is `changed`: it stops being offered and a card
//!   asks again. Only the user's connection calls `plugins/approve` and `plugins/disable` (the method registry's
//!   classes); no agent tool or manager tool reaches them.
//! - Which approved plugins run for a project is the settings' ([`Plugins::enabled_for`], [`Plugins::rules_for`]): the
//!   global lists, and a project's own from its private workspace file, which the editor sends as `config/settings`.
//! - [`io`]: the plugin host's I/O policy (its key-value store with the manifest's quota, and the HTTP address
//!   decision); [`hub_io`]: the host's `HostIo` over it ([`host_io`]: one per session or job). Running a plugin is
//!   the host's.

pub mod hub_io;
pub mod io;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use brokkr::{Installed, Manifest, Point, VerdictKind};
use eitri::Kind;
use norn::hooks::Rule;
use runstav::methods::plugins::{
    ApproveParams, DisableParams, HookReach, PluginList, PluginRow, PluginState, Reach,
};
use runstav::wire::{Error, ErrorCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use vitni::decisions_db::{self, APPROVAL};

use crate::dispatch::Caller;
use crate::host::Host;
use crate::settings::Settings;

/// An installed plugin whose files the user approved and that has not changed since: what the host is handed.
pub type Plugin = Installed;

const SETTING_PLUGINS: &str = "agents.plugins";
const SETTING_RULES: &str = "agents.hook-rules";
const SETTING_RULES_OFF: &str = "agents.hook-rules-off";

fn error(code: ErrorCode, message: impl ToString, path: Option<&str>) -> Error {
    Error::new(code, message.to_string()).with_path_opt(path.map(str::to_owned))
}

fn internal(e: impl std::fmt::Display) -> Error {
    error(ErrorCode::Internal, e.to_string(), None)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    saman::lock(m)
}

/// The lower-case hex of a hash.
pub fn hex(hash: &[u8; 32]) -> String {
    use std::fmt::Write;
    hash.iter().fold(String::with_capacity(64), |mut s, b| {
        annall::done(write!(s, "{b:02x}"), "write");
        s
    })
}

fn point_name(p: Point) -> &'static str {
    match p {
        Point::BeforeTool => "before-tool",
        Point::AfterEdit => "after-edit",
        Point::BeforeCommit => "before-commit",
        Point::AtReview => "at-review",
    }
}

fn verdict_name(v: VerdictKind) -> &'static str {
    match v {
        VerdictKind::Allow => "allow",
        VerdictKind::Deny => "deny",
        VerdictKind::Change => "change",
        VerdictKind::Annotate => "annotate",
    }
}

/// Everything a manifest lets a plugin do, in the wire's words.
pub fn reach_of(m: &Manifest) -> Reach {
    Reach {
        abilities: m
            .abilities
            .iter()
            .map(|a| a.name.as_str().to_owned())
            .collect(),
        hosts: m
            .hosts
            .iter()
            .map(|h| format!("{}:{}", h.host(), h.port()))
            .collect(),
        hooks: m
            .hooks
            .iter()
            .map(|h| {
                let f = h.filter.clone().unwrap_or_default();
                HookReach {
                    point: point_name(h.point).into(),
                    verdicts: h.verdicts.iter().map(|v| verdict_name(*v).into()).collect(),
                    tool_kinds: f.tool_kinds,
                    tools: f.tools,
                    paths: f.paths.iter().map(|g| g.as_str().to_owned()).collect(),
                    advisory: h.advisory,
                }
            })
            .collect(),
        kv_bytes: Some(m.kv_bytes.unwrap_or(brokkr::manifest::MAX_KV_BYTES)),
    }
}

/// What a plugin's `approval` row in `decisions.db` says (its body, as JSON).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Stored {
    approved_hash: Option<String>,
    approved_at: Option<f64>,
    enabled: bool,
    approved_reach: Option<Reach>,
}

fn state_of(stored: Option<&Stored>, hash: &str) -> PluginState {
    match stored {
        None
        | Some(Stored {
            approved_hash: None,
            ..
        }) => PluginState::Unapproved,
        Some(s) if s.approved_hash.as_deref() != Some(hash) => PluginState::Changed,
        Some(s) if !s.enabled => PluginState::Disabled,
        Some(_) => PluginState::Approved,
    }
}

/// A plugin's state moved: `None` when it is gone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub name: String,
    pub state: Option<PluginState>,
}

/// The list as read now, and what moved since the last look.
#[derive(Debug, Default)]
pub struct Synced {
    pub rows: Vec<PluginRow>,
    pub changes: Vec<Change>,
}

/// The state of the last look.
#[derive(Default)]
struct Snapshot {
    states: BTreeMap<String, PluginState>,
    /// The approved ones, in name order.
    approved: Vec<Arc<Plugin>>,
    /// Every plugin's row, as of the look.
    rows: Vec<PluginRow>,
    /// The ticket of the look that wrote this: a look that began earlier does not replace it ([`Plugins::sync`]).
    applied: u64,
}

struct Open {
    root: PathBuf,
    /// `runtime.db`: the hash of each plugin's files on disk, and the plugins' key-value stores.
    db: urdr::Handle,
    /// `decisions.db`: the approvals.
    kept: urdr::Handle,
    settings: Arc<Settings>,
}

/// The hub's plugins. Opened once at start ([`Plugins::open`]); every method answers an error before that.
#[derive(Default)]
pub struct Plugins {
    /// The bus this is the owner of `plugins` on, once the hub made it so ([`Plugins::publish_to`]).
    bus: OnceLock<straumr::Volatile>,
    open: OnceLock<Open>,
    /// The old approvals of `runtime.db` taken over, once ([`adopt`]).
    adopted: tokio::sync::OnceCell<()>,
    snap: Mutex<Snapshot>,
    /// The tickets of the looks, in the order they began: two racing syncs never announce the same change (the diff and
    /// the write are one step under `snap`), and the one that began first never replaces the later one's result.
    looking: std::sync::atomic::AtomicU64,
    /// The network plugins reach, made at the first [`host_io`].
    net: OnceLock<Arc<hub_io::Net>>,
    /// The plugin host, started at the first plugin call ([`Plugins::host`]).
    host: Arc<OnceLock<villa::Result<brokkr::Host>>>,
    /// The plugins loaded into it, by the hash the user approved: a plugin is read and checked once per approval.
    loaded: Arc<Mutex<BTreeMap<[u8; 32], Arc<brokkr::Plugin>>>>,
    /// The ability calls waiting for a card's answer.
    waits: Arc<Waits>,
    /// The ability tools of the last plugin set asked for, by its [`Plugins::set_key`].
    pub tools: Mutex<BTreeMap<String, Arc<Vec<crate::abilities::AbilityTool>>>>,
}

/// The hub's one plugin host, started at the first ask, or why it could not start.
fn host_of(cell: &OnceLock<villa::Result<brokkr::Host>>) -> villa::Result<&brokkr::Host> {
    cell.get_or_init(|| {
        brokkr::Host::new(brokkr::Limits::default())
            .map_err(|e| villa::Error::invalid(e.to_string()))
    })
    .as_ref()
    .map_err(|e| {
        villa::Error::unavailable(format!("the plugin host did not start: {}", e.message()))
    })
}

/// What loading plugins needs of [`Plugins`], owned: so the load (reads, hashes, compiles) runs on a CPU thread.
#[derive(Clone)]
pub struct Loader {
    host: Arc<OnceLock<villa::Result<brokkr::Host>>>,
    loaded: Arc<Mutex<BTreeMap<[u8; 32], Arc<brokkr::Plugin>>>>,
}

impl Loader {
    /// See [`Plugins::loaded`].
    pub fn loaded(
        &self,
        b: &saman::Blocking,
        plugins: &[Arc<Plugin>],
    ) -> Vec<Result<Arc<brokkr::Plugin>, (String, String)>> {
        plugins
            .iter()
            .map(|p| {
                let name = p.manifest.name.as_str().to_owned();
                if let Some(l) = lock(&self.loaded).get(&p.hash) {
                    return Ok(l.clone());
                }
                let host =
                    host_of(&self.host).map_err(|e| (name.clone(), e.message().to_owned()))?;
                let l = Arc::new(host.load(b, p, p.hash).map_err(|e| (name, e.to_string()))?);
                lock(&self.loaded).insert(p.hash, l.clone());
                Ok(l)
            })
            .collect()
    }
}

/// The ability calls waiting on matrix cards: who waits on which card, how many wait, and how many cards a call that
/// ended withdrew. Tests wait on the two counters (the handshake), never on a clock.
pub struct Waits {
    next: std::sync::atomic::AtomicU64,
    by_id: Mutex<BTreeMap<u64, (i64, tokio::sync::oneshot::Sender<()>)>>,
    count: tokio::sync::watch::Sender<usize>,
    withdrawn: tokio::sync::watch::Sender<u64>,
}

impl Default for Waits {
    fn default() -> Self {
        Waits {
            next: std::sync::atomic::AtomicU64::new(0),
            by_id: Mutex::new(BTreeMap::new()),
            count: tokio::sync::watch::channel(0).0,
            withdrawn: tokio::sync::watch::channel(0).0,
        }
    }
}

/// One call's place among the waiters of a card; leaving it (the answer came, or the call ended) takes it out.
pub struct CardWait {
    waits: Arc<Waits>,
    id: u64,
    /// Resolves when the card is settled.
    pub settled: tokio::sync::oneshot::Receiver<()>,
}

impl Drop for CardWait {
    fn drop(&mut self) {
        lock(&self.waits.by_id).remove(&self.id);
        self.waits.count.send_modify(|n| *n -= 1);
    }
}

/// The I/O of the plugin calls of CTX (a session or a job, with the network cell it launched with; none: every request
/// is refused), for the plugins with MANIFESTS: one per session or job, handed to the host at each of its calls.
pub fn host_io(
    f: &dyn Host,
    ctx: Option<(io::IoCtx, dromi::launch::NetCell)>,
    manifests: &[&Manifest],
) -> Result<Arc<hub_io::HubIo>, Error> {
    let o = f.plugins().opened()?;
    let net = f
        .plugins()
        .net
        .get_or_init(|| Arc::new(hub_io::Net::system()))
        .clone();
    Ok(Arc::new(hub_io::HubIo::new(
        ctx,
        manifests,
        hub_io::HubParts {
            db: o.db.clone(),
            settings: o.settings.clone(),
            host_addrs: f.browser_nevers().host_addrs.shared(),
            writer: f.writer().clone(),
            net,
        },
    )))
}

impl Plugins {
    /// These plugins are the owner of `plugins` on BUS from now on: their truth is the folder and the user's approvals
    /// read at each start, so the instance is made for this run of the hub, and each look that found a change is one
    /// change there, naming the plugins.
    pub fn publish_to(&self, bus: &straumr::Bus, instance: String) {
        if self
            .bus
            .set(straumr::Volatile::new(bus, "plugins", instance))
            .is_err()
        {
            tracing::warn!("the plugins publish on a bus already");
        }
    }

    /// CHANGES, found by one look at the folder, as one change on the bus.
    fn transition(&self, changes: &[Change]) {
        if let Some(owner) = self.bus.get() {
            owner.transition(straumr::Delta::Plugins {
                names: changes.iter().map(|c| c.name.clone()).collect(),
            });
        }
    }

    /// The plugins under ROOT (`<data>/plugins`), the hashes of their files in DB (`runtime.db`), their approvals in KEPT
    /// (`decisions.db`) and the lists in SETTINGS.
    pub fn open(
        &self,
        root: PathBuf,
        db: urdr::Handle,
        kept: urdr::Handle,
        settings: Arc<Settings>,
    ) {
        annall::done(
            self.open.set(Open {
                root,
                db,
                kept,
                settings,
            }),
            "plugins",
        );
    }

    /// [`Plugins::opened`], after the approvals an older hub kept in `runtime.db` moved to `decisions.db`: every read and
    /// write of an approval goes through this.
    async fn ready(&self) -> Result<&Open, Error> {
        let o = self.opened()?;
        self.adopted
            .get_or_try_init(|| adopt(&o.db, &o.kept))
            .await?;
        Ok(o)
    }

    /// Every plugin's row and the names the user's setting turns on, as of the last [`Plugins::sync`]: memory only,
    /// for the Extensions list's rows.
    pub fn last_rows(&self) -> (Vec<PluginRow>, Vec<String>) {
        let on = self
            .enabled_for(None)
            .iter()
            .map(|p| p.manifest.name.as_str().to_owned())
            .collect();
        (lock(&self.snap).rows.clone(), on)
    }

    /// The approved plugins that run for PROJECT and have an ability, as of the last [`Plugins::sync`].
    pub fn abilities_for(&self, project: Option<&str>) -> Vec<Arc<Plugin>> {
        let mut all = self.enabled_for(project);
        all.retain(|p| !p.manifest.abilities.is_empty());
        all
    }

    /// What identifies a set of plugins: their hashes in order (empty for none).
    pub fn set_key(set: &[Arc<Plugin>]) -> String {
        set.iter()
            .map(|p| hex(&p.hash))
            .collect::<Vec<_>>()
            .join(",")
    }

    /// A call starts waiting for CARD's answer.
    pub fn wait_card(&self, card: i64) -> CardWait {
        let (tx, settled) = tokio::sync::oneshot::channel();
        let id = self
            .waits
            .next
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        lock(&self.waits.by_id).insert(id, (card, tx));
        self.waits.count.send_modify(|n| *n += 1);
        CardWait {
            waits: self.waits.clone(),
            id,
            settled,
        }
    }

    /// CARD was settled: the calls waiting on it go on.
    pub fn card_settled(&self, card: i64) {
        let mut by = lock(&self.waits.by_id);
        let ids: Vec<u64> = by
            .iter()
            .filter(|(_, (c, _))| *c == card)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            if let Some((_, tx)) = by.remove(&id) {
                annall::done(tx.send(()), "tx send");
            }
        }
    }

    /// How many calls wait on a card now.
    pub fn waiting(&self) -> tokio::sync::watch::Receiver<usize> {
        self.waits.count.subscribe()
    }

    /// How many cards calls that ended have withdrawn so far.
    pub fn withdrawn(&self) -> tokio::sync::watch::Receiver<u64> {
        self.waits.withdrawn.subscribe()
    }

    /// A card withdrawn because its call ended.
    pub fn note_withdrawn(&self) {
        self.waits.withdrawn.send_modify(|n| *n += 1);
    }

    fn opened(&self) -> Result<&Open, Error> {
        self.open
            .get()
            .ok_or_else(|| internal("the plugins are not open yet"))
    }

    /// The hub's one plugin host (its guest runtime and epoch ticker start with it), or why it could not start.
    pub fn host(&self) -> villa::Result<&brokkr::Host> {
        host_of(&self.host)
    }

    /// PLUGINS loaded into the host, in their order: each the first time its approved hash is asked for (its files
    /// read and hashed again, then compiled), then from memory, so the code that runs is the code that was approved
    /// whatever the folder holds later. One that does not load is named with why.
    pub fn loaded(
        &self,
        b: &saman::Blocking,
        plugins: &[Arc<Plugin>],
    ) -> Vec<Result<Arc<brokkr::Plugin>, (String, String)>> {
        self.loader().loaded(b, plugins)
    }

    /// The parts of [`Plugins::loaded`] a blocking thread may own: the host and the loaded set (shared with this).
    pub fn loader(&self) -> Loader {
        Loader {
            host: self.host.clone(),
            loaded: self.loaded.clone(),
        }
    }

    /// The folder is read again: the list, and what changed since the last look (every plugin at the first).
    pub async fn sync(&self) -> Result<Synced, Error> {
        let ticket = self
            .looking
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        let o = self.ready().await?;
        let root = o.root.clone();
        let present = eitri::fs::is_dir_async(&root).await;
        let scanned = crate::clock::blocking(move |b| brokkr::scan(b, &root))
            .await
            .map_err(internal)?;
        let mut stored = read_rows(&o.kept).await;
        let on_disk = seen_names(&o.db).await?;
        // what `plugins remove` took away since the last look: only this drops a plugin's kept data
        let known: std::collections::BTreeSet<String> =
            stored.keys().chain(&on_disk).cloned().collect();
        let at = o.root.clone();
        let removed: Vec<String> = crate::clock::blocking(move |b| {
            known
                .into_iter()
                .filter(|n| eitri::fs::present(b, removed_mark(&at, n)))
                .collect()
        })
        .await
        .map_err(internal)?;
        for name in &removed {
            decisions_db::del(&o.kept, APPROVAL, name).await;
            stored.remove(name);
        }

        // the hash on disk now, kept for the next approval check
        let seen: Vec<(String, String)> = scanned
            .iter()
            .filter_map(|r| r.as_ref().ok())
            .map(|i| (i.manifest.name.as_str().to_owned(), hex(&i.hash)))
            .collect();
        let gone: Vec<String> = if present {
            stored
                .keys()
                .chain(&on_disk)
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .filter(|n| {
                    !scanned.iter().any(|r| match r {
                        Ok(i) => i.manifest.name.as_str() == n.as_str(),
                        Err((folder, _)) => folder == *n,
                    })
                })
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        for name in &gone {
            decisions_db::del(&o.kept, APPROVAL, name).await;
        }
        if !seen.is_empty() || !gone.is_empty() || !removed.is_empty() {
            let dropped = removed.clone();
            o.db.write(move |c| {
                for name in &dropped {
                    c.execute("delete from plugin_kv where plugin = ?1", [name])?;
                }
                for name in &gone {
                    c.execute("delete from plugin where name = ?1", [name])?;
                }
                for (name, hash) in &seen {
                    c.execute(
                        "insert into plugin(name, hash) values (?1, ?2) \
                         on conflict(name) do update set hash = excluded.hash",
                        (name, hash),
                    )?;
                }
                Ok(())
            })
            .await
            .map_err(internal)?;
        }
        // the data is gone: now the marks may go
        if !removed.is_empty() {
            let at = o.root.clone();
            crate::clock::blocking(move |b| {
                for name in &removed {
                    annall::done(
                        eitri::fs::remove_file(b, removed_mark(&at, name)),
                        "std::fs::remove_file",
                    );
                }
            })
            .await
            .map_err(internal)?;
        }

        let mut rows = Vec::new();
        let mut approved = Vec::new();
        for r in scanned {
            match r {
                Ok(inst) => {
                    let h = hex(&inst.hash);
                    let st = stored.get(inst.manifest.name.as_str());
                    let state = state_of(st, &h);
                    let reach = (state == PluginState::Changed)
                        .then(|| st.and_then(|s| s.approved_reach.clone()))
                        .flatten();
                    rows.push(row_of(&inst, state, reach));
                    if state == PluginState::Approved {
                        approved.push(Arc::new(inst));
                    }
                }
                Err((folder, e)) => rows.push(PluginRow {
                    name: folder,
                    version: None,
                    hash: None,
                    state: PluginState::Broken,
                    abilities: Vec::new(),
                    hooks: Vec::new(),
                    hosts: Vec::new(),
                    kv_bytes: None,
                    approved_reach: None,
                    problem: Some(e.to_string()),
                }),
            }
        }

        let mut changes = Vec::new();
        {
            let mut snap = lock(&self.snap);
            // a look that began later has written already: its rows are newer, and this look announces nothing
            if snap.applied > ticket {
                return Ok(Synced {
                    rows: snap.rows.clone(),
                    changes: Vec::new(),
                });
            }
            snap.applied = ticket;
            let now: BTreeMap<String, PluginState> =
                rows.iter().map(|r| (r.name.clone(), r.state)).collect();
            for (name, state) in &now {
                if snap.states.get(name) != Some(state) {
                    changes.push(Change {
                        name: name.clone(),
                        state: Some(*state),
                    });
                }
            }
            for name in snap.states.keys().filter(|n| !now.contains_key(*n)) {
                changes.push(Change {
                    name: name.clone(),
                    state: None,
                });
            }
            snap.states = now;
            snap.approved = approved;
            snap.rows = rows.clone();
        }
        Ok(Synced { rows, changes })
    }

    /// Approve the plugin NAME whose files hash to HASH, the hash the user was shown. The files are read again first: a
    /// plugin whose files are not these any more is refused, and so is one that is broken or not installed.
    pub async fn approve(&self, name: &str, hash: &str) -> Result<(PluginRow, Vec<Change>), Error> {
        let installed = self.installed(name).await?;
        let now = hex(&installed.hash);
        if now != hash {
            return Err(error(
                ErrorCode::InvalidParams,
                format!(
                    "{name} is not the plugin you were shown: its files hash to {now} now, not {hash}; look at it again"
                ),
                Some("hash"),
            ));
        }
        let o = self.ready().await?;
        keep(
            &o.kept,
            name,
            &Stored {
                approved_hash: Some(now),
                approved_at: Some(crate::clock::wall_secs()),
                enabled: true,
                approved_reach: Some(reach_of(&installed.manifest)),
            },
        )
        .await?;
        self.after(name).await
    }

    /// Switch the plugin NAME off until the user approves it again.
    pub async fn disable(&self, name: &str) -> Result<(PluginRow, Vec<Change>), Error> {
        self.installed(name).await?;
        let o = self.ready().await?;
        let mut stored = read_rows(&o.kept).await.remove(name).unwrap_or(Stored {
            approved_hash: None,
            approved_at: None,
            enabled: true,
            approved_reach: None,
        });
        stored.enabled = false;
        keep(&o.kept, name, &stored).await?;
        self.after(name).await
    }

    /// NAME as installed now (the folder is read again), or why not.
    async fn installed(&self, name: &str) -> Result<Installed, Error> {
        let o = self.opened()?;
        let root = o.root.clone();
        let scanned = crate::clock::blocking(move |b| brokkr::scan(b, &root))
            .await
            .map_err(internal)?;
        for r in scanned {
            match r {
                Ok(i) if i.manifest.name.as_str() == name => return Ok(i),
                Err((folder, e)) if folder == name => {
                    return Err(error(
                        ErrorCode::InvalidParams,
                        format!("{name} is broken and cannot be approved: {e}"),
                        Some("name"),
                    ));
                }
                _ => {}
            }
        }
        Err(error(
            ErrorCode::InvalidParams,
            format!("no plugin {name} is installed"),
            Some("name"),
        ))
    }

    /// The row of NAME after a change, and what moved.
    async fn after(&self, name: &str) -> Result<(PluginRow, Vec<Change>), Error> {
        let Synced { rows, changes } = self.sync().await?;
        let row = rows
            .into_iter()
            .find(|r| r.name == name)
            .ok_or_else(|| internal(format!("{name} vanished")))?;
        Ok((row, changes))
    }

    /// The approved plugins that run for PROJECT (none: the global list), in the list's order, as of the last
    /// [`Plugins::sync`]. A project's own list, when its private workspace file set one, replaces the global one. A
    /// listed plugin that is not approved, or whose files changed, is left out.
    pub fn enabled_for(&self, project: Option<&str>) -> Vec<Arc<Plugin>> {
        let Ok(o) = self.opened() else {
            return Vec::new();
        };
        let list = project
            .and_then(|p| o.settings.project_value(SETTING_PLUGINS, p))
            .or_else(|| o.settings.effective(SETTING_PLUGINS, None).map(|(v, _)| v));
        let names: Vec<String> = list
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let snap = lock(&self.snap);
        let mut out: Vec<Arc<Plugin>> = Vec::new();
        for n in names {
            if let Some(p) = snap.approved.iter().find(|p| p.manifest.name.as_str() == n)
                && !out.iter().any(|q| q.manifest.name == p.manifest.name)
            {
                out.push(p.clone());
            }
        }
        out
    }

    /// The hook rules in force for PROJECT: the global rules minus those whose `id` the project switched off, then the
    /// project's own (a rule the project's list repeats from the global one counts once).
    pub fn rules_for(&self, project: Option<&str>) -> Vec<Rule> {
        let Ok(o) = self.opened() else {
            return Vec::new();
        };
        let list = |v: Option<Value>| -> Vec<Value> {
            match v {
                Some(Value::Array(a)) => a,
                _ => Vec::new(),
            }
        };
        let norm = |v: Vec<Value>| -> Vec<Value> {
            match crate::settings::hook_rules(&Value::Array(v)) {
                Ok(Value::Array(a)) => a,
                _ => Vec::new(),
            }
        };
        let global = norm(list(
            o.settings.effective(SETTING_RULES, None).map(|(v, _)| v),
        ));
        let (own, off): (Vec<Value>, Vec<String>) = match project {
            None => (Vec::new(), Vec::new()),
            Some(p) => (
                norm(list(o.settings.project_value(SETTING_RULES, p))),
                o.settings
                    .project_value(SETTING_RULES_OFF, p)
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default(),
            ),
        };
        let mut all: Vec<Value> = global
            .iter()
            .filter(|r| {
                !r.get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| off.iter().any(|o| o == id))
            })
            .cloned()
            .collect();
        all.extend(own.into_iter().filter(|r| !global.contains(r)));
        norn::hooks::parse_rules(&Value::Array(all)).unwrap_or_default()
    }
}

fn row_of(inst: &Installed, state: PluginState, approved_reach: Option<Reach>) -> PluginRow {
    let reach = reach_of(&inst.manifest);
    PluginRow {
        name: inst.manifest.name.as_str().to_owned(),
        version: Some(inst.manifest.version.clone()),
        hash: runstav::types::Hex64::new(hex(&inst.hash)).ok(),
        state,
        abilities: reach.abilities,
        hooks: reach.hooks,
        hosts: reach.hosts,
        kv_bytes: Some(
            inst.manifest
                .kv_bytes
                .unwrap_or(brokkr::manifest::MAX_KV_BYTES),
        ),
        approved_reach,
        problem: None,
    }
}

/// Every approval row of `decisions.db`. A row that does not read is left out: its plugin is unapproved, and the user
/// is asked again (never the other way round).
async fn read_rows(kept: &urdr::Handle) -> BTreeMap<String, Stored> {
    decisions_db::all(kept, APPROVAL)
        .await
        .into_iter()
        .filter_map(|(name, body)| match serde_json::from_str::<Stored>(&body) {
            Ok(s) => Some((name, s)),
            Err(e) => {
                tracing::warn!("the approval of the plugin {name} does not read: {e}");
                None
            }
        })
        .collect()
}

/// NAME's approval, kept.
async fn keep(kept: &urdr::Handle, name: &str, stored: &Stored) -> Result<(), Error> {
    let body = serde_json::to_string(stored).map_err(internal)?;
    if decisions_db::put(kept, APPROVAL, name, &body).await {
        Ok(())
    } else {
        Err(internal(format!(
            "the approval of {name} was not kept: decisions.db does not write"
        )))
    }
}

/// The names of the plugins `runtime.db`'s `plugin` table has a row for.
async fn seen_names(db: &urdr::Handle) -> Result<Vec<String>, Error> {
    db.read(|c| {
        let mut st = c.prepare("select name from plugin order by name")?;
        let rows = st
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })
    .await
    .map_err(internal)
}

/// The first start of a hub with `decisions.db`: the approvals an older hub kept in `runtime.db`'s `plugin` table move
/// to it (one transaction, only when it holds no approval yet), and the table's approval columns are cleared. A crash
/// between the two leaves the old columns set and unread: the file has approvals by then, so they are never taken a
/// second time.
async fn adopt(db: &urdr::Handle, kept: &urdr::Handle) -> Result<(), Error> {
    if decisions_db::holds(kept, APPROVAL).await {
        return Ok(());
    }
    let old: Vec<(String, Stored)> = db
        .read(|c| {
            let mut st = c.prepare(
                "select name, approved_hash, approved_at, enabled, approved_reach from plugin \
                 where approved_hash is not null or enabled = 0 order by name",
            )?;
            let rows = st
                .query_map([], |r| {
                    let reach: Option<String> = r.get(4)?;
                    Ok((
                        r.get::<_, String>(0)?,
                        Stored {
                            approved_hash: r.get(1)?,
                            approved_at: r.get(2)?,
                            enabled: r.get::<_, i64>(3)? != 0,
                            approved_reach: reach.and_then(|t| serde_json::from_str(&t).ok()),
                        },
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
        .map_err(internal)?;
    if old.is_empty() {
        return Ok(());
    }
    let rows = old
        .iter()
        .map(|(n, s)| Ok((n.clone(), serde_json::to_string(s).map_err(internal)?)))
        .collect::<Result<Vec<_>, Error>>()?;
    if !decisions_db::put_many(kept, APPROVAL, rows).await {
        return Err(internal("decisions.db does not take the old approvals"));
    }
    db.write(|c| {
        c.execute(
            "update plugin set approved_hash = null, approved_at = null, approved_reach = null, enabled = 1",
            [],
        )?;
        Ok(())
    })
    .await
    .map_err(internal)
}

// ------------------------------------------------------------------------------------------------- the methods

/// `plugins/list`.
pub async fn list(
    f: &dyn Host,
    _: &Caller,
    _: runstav::methods::Empty,
) -> Result<PluginList, Error> {
    let synced = f.plugins().sync().await?;
    announce(f, &synced.rows, &synced.changes).await;
    Ok(PluginList {
        plugins: synced.rows,
    })
}

/// `plugins/approve`.
pub async fn approve(f: &dyn Host, _: &Caller, p: ApproveParams) -> Result<PluginRow, Error> {
    let (row, changes) = f
        .plugins()
        .approve(p.name.0.as_str(), p.hash.as_str())
        .await?;
    announce(f, std::slice::from_ref(&row), &changes).await;
    Ok(row)
}

/// `plugins/disable`.
pub async fn disable(f: &dyn Host, _: &Caller, p: DisableParams) -> Result<PluginRow, Error> {
    let (row, changes) = f.plugins().disable(p.name.0.as_str()).await?;
    announce(f, std::slice::from_ref(&row), &changes).await;
    Ok(row)
}

/// The hub looked at the folder at its start: plugins waiting for the user have their cards.
pub async fn start(f: &dyn Host) {
    match f.plugins().sync().await {
        Ok(s) => announce(f, &s.rows, &s.changes).await,
        Err(e) => tracing::warn!("the installed plugins were not read: {}", e.message),
    }
}

/// CHANGES as one change of `plugins` on the bus, and the cards of the plugins ROWS shows: one for each that waits for the user
/// (`unapproved`, `changed`), none for the others, and the ones of a removed plugin withdrawn.
async fn announce(f: &dyn Host, rows: &[PluginRow], changes: &[Change]) {
    // the plugins that run for a session may have moved: its snapshot says so
    f.plugins_refresh();
    if changes.is_empty() {
        return;
    }
    f.plugins().transition(changes);
    let wanted: Vec<(String, String, &'static str)> = rows
        .iter()
        .filter_map(|r| {
            let why = match r.state {
                PluginState::Unapproved => "unapproved",
                PluginState::Changed => "changed",
                _ => return None,
            };
            Some((
                r.name.clone(),
                r.hash.as_ref().map(|h| h.as_str().to_owned())?,
                why,
            ))
        })
        .collect();
    let touched: Vec<String> = changes.iter().map(|c| c.name.clone()).collect();
    let at = crate::clock::wall_secs();
    let r = f
        .writer()
        .db
        .write(
            urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "plugins"),
            move |tx| {
                let open: Vec<(i64, String, String, String)> = {
                    let mut st = tx.sql().prepare(
                        "select id, data from card where kind = 'plugin' and state = 'open'",
                    )?;
                    let rows = st
                        .query_map([], |r| {
                            Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
                        })?
                        .collect::<Result<Vec<_>, _>>()?;
                    rows.into_iter()
                        .filter_map(|(id, data)| {
                            let d: Value = serde_json::from_str(&data?).ok()?;
                            let field = |k: &str| d.get(k)?.as_str().map(str::to_owned);
                            Some((id, field("plugin")?, field("hash")?, field("why")?))
                        })
                        .collect()
                };
                for (id, name, hash, why) in &open {
                    if !touched.contains(name) {
                        continue;
                    }
                    let keep = wanted
                        .iter()
                        .any(|(n, h, w)| n == name && h == hash && *w == why.as_str());
                    if !keep {
                        norn::write::cards::card_withdraw(tx, *id, at)?;
                    }
                }
                for (name, hash, why) in &wanted {
                    if !touched.contains(name)
                        || open
                            .iter()
                            .any(|(_, n, h, w)| n == name && h == hash && w.as_str() == *why)
                    {
                        continue;
                    }
                    let title = if *why == "changed" {
                        format!("plugin {name} changed since you approved it: look at it again")
                    } else {
                        format!("plugin {name} is installed and waits for your approval")
                    };
                    norn::write::cards::card_create(
                        tx,
                        norn::write::cards::NewCard {
                            job: None,
                            task: None,
                            kind: Some("plugin".into()),
                            title: Some(title),
                            data: Some(json!({
                                "plugin": name, "hash": hash, "why": why, "choices": ["review"],
                            })),
                        },
                        at,
                    )?;
                }
                Ok(())
            },
        )
        .await;
    match r {
        Ok(()) => f.writer().signals.wrote(),
        Err(e) => tracing::warn!("the plugin cards were not updated: {e}"),
    }
}

// ------------------------------------------------------------------------------------------------- install

/// A plugin copied into the data folder.
#[derive(Debug, PartialEq, Eq)]
pub struct Installation {
    pub name: String,
    pub version: String,
    /// The hash the user approves: lower-case hex.
    pub hash: String,
}

/// Copy the plugin folder SRC (`plugin.json` and `plugin.wasm`, read beneath it, no link followed) to ROOT/NAME with
/// mode 0700. A plugin of that name is installed already: refused, unless REPLACE (the new files take the folder's
/// place whole, and the plugin turns `changed` if it was approved). The files are parsed first; nothing is copied for a
/// manifest that does not read.
pub fn install(
    b: &saman::Blocking,
    root: &Path,
    src: &Path,
    replace: bool,
) -> villa::Result<Installation> {
    use brokkr::store::MAX_WASM_BYTES;
    let src = eitri::fs::canonicalize(b, src)
        .map_err(|e| villa::Error::invalid(format!("{}: {e}", src.display())))?;
    let dir = eitri::open_path(b, &src, Kind::Dir)
        .map_err(|e| villa::Error::io(format!("{}: {e}", src.display())))?;
    let read = |file: &str, cap: u64| {
        eitri::read_regular(b, dir.fd.as_fd(), Path::new(file), cap)
            .map_err(|e| villa::Error::io(format!("{}: {file}: {e}", src.display())))
    };
    let manifest_bytes = read("plugin.json", brokkr::manifest::MAX_MANIFEST_BYTES)?;
    let wasm = read("plugin.wasm", MAX_WASM_BYTES)?;
    let manifest = brokkr::parse(&manifest_bytes)
        .map_err(|e| villa::Error::invalid(format!("plugin.json: {e}")))?;
    let name = manifest.name.as_str().to_owned();
    if eitri::fs::symlink_metadata(b, root.join(&name)).is_ok() && !replace {
        return Err(villa::Error::invalid(format!(
            "{name} is installed already: install it with --replace to put these files in its place"
        )));
    }
    private_dir(b, root).map_err(|e| villa::Error::invalid(e.to_string()))?;
    // ROOT by its true name, as SRC: a link above it (macOS's /var, a moved home) is the system's; the files below
    // it are written with none followed
    let root = &eitri::fs::canonicalize(b, root)
        .map_err(|e| villa::Error::invalid(format!("{}: {e}", root.display())))?;
    let dest = root.join(&name);
    let parent = root.parent().ok_or_else(|| {
        villa::Error::invalid(format!("{}: has no parent folder", root.display()))
    })?;
    let stage = parent.join(format!(".plugin-new-{name}-{}", std::process::id()));
    annall::done(
        eitri::fs::remove_dir_all(b, &stage),
        "std::fs::remove_dir_all",
    );
    let made = (|| -> villa::Result<()> {
        private_dir(b, &stage)?;
        let pinned =
            eitri::open_path(b, &stage, Kind::Dir).map_err(|e| villa::Error::io(e.to_string()))?;
        for (file, bytes) in [("plugin.json", &manifest_bytes), ("plugin.wasm", &wasm)] {
            eitri::write_regular(b, pinned.fd.as_fd(), Path::new(file), bytes, 0o600)
                .map_err(|e| villa::Error::io(format!("{file}: {e}")))?;
        }
        put_in_place(b, &stage, &dest)
    })();
    // after a replace the stage holds the plugin that was there; after a failure, the new files
    annall::done(
        eitri::fs::remove_dir_all(b, &stage),
        "std::fs::remove_dir_all",
    );
    made?;
    Ok(Installation {
        name,
        version: manifest.version.clone(),
        hash: hex(&brokkr::plugin_hash(&manifest_bytes, &wasm)),
    })
}

/// The folder STAGE in the place of DEST. What was at DEST is in STAGE then. In one step, so that no look of the hub
/// finds no plugin and drops its approval and its kept data; a failure leaves DEST as it was.
fn put_in_place(b: &saman::Blocking, stage: &Path, dest: &Path) -> villa::Result<()> {
    let failed = |e: &dyn std::fmt::Display| villa::Error::io(format!("{}: {e}", dest.display()));
    if eitri::fs::symlink_metadata(b, dest).is_err() {
        return eitri::fs::rename(b, stage, dest).map_err(|e| failed(&e));
    }
    eitri::exchange_folders(b, stage, dest).map_err(|e| failed(&e))
}

/// DIR made (with its parents) and set to 0700.
fn private_dir(b: &saman::Blocking, dir: &Path) -> villa::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| villa::Error::io(format!("{}: {e}", dir.display())))?;
    eitri::fs::set_permissions(b, dir, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| villa::Error::io(format!("{}: {e}", dir.display())))
}

/// The mark that [`remove`] leaves beside ROOT: at its next look the hub drops NAME's kept data, and the mark.
fn removed_mark(root: &Path, name: &str) -> std::path::PathBuf {
    root.with_file_name(format!(".plugin-removed-{name}"))
}

/// Delete the installed plugin NAME's folder. The hub forgets its approval and its kept data at its next look. A folder
/// that goes by another way loses the approval alone.
pub fn remove(b: &saman::Blocking, root: &Path, name: &str) -> villa::Result<()> {
    if brokkr::PluginName::try_from(name.to_owned()).is_err() {
        return Err(villa::Error::invalid(format!(
            "{name:?} is not a plugin name"
        )));
    }
    let dir = root.join(name);
    if eitri::fs::symlink_metadata(b, &dir).is_err() {
        return Err(villa::Error::invalid(format!(
            "no plugin {name} is installed"
        )));
    }
    // before the delete: a look between the two must find the mark
    let mark = removed_mark(root, name);
    eitri::fs::write(b, &mark, b"")
        .map_err(|e| villa::Error::io(format!("{}: {e}", mark.display())))?;
    eitri::fs::remove_dir_all(b, &dir).map_err(|e| {
        annall::done(eitri::fs::remove_file(b, &mark), "std::fs::remove_file");
        villa::Error::io(format!("{}: {e}", dir.display()))
    })
}
