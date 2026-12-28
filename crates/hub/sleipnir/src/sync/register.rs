//! The runner's disk register (editing-model design §4.8): one entry per item drgnx made under the runner folder, so the
//! guard reads what it may remove from here, never from path patterns (docs/develop/sleipnir.md, "Disk and caches").
//!
//! `<root>/register.json` holds `{"version": 7, "items": [{"item": DiskItem, "rel": PATH, "state": …, "uses": …, "image": …},
//! …]}` with the hub's last policy, the next trash number and the boot id of the last
//! restart pass (`boot`, the reboot rule), and the results of the builds (`results`, [`forseti::results`]).
//! Every change is made under `<root>/register.lock` (an `flock`, so `serve` and other processes of the runner take
//! turns): the file is read again, changed, and written whole as a new file renamed over the old one, so a crash
//! mid-write leaves the old register. A register that does not parse is an error, never an empty register; a version 1
//! or 2 register is read forward and written as version 3 at its first open. A stored policy that does not fit the
//! policy of this build is dropped (the hub sends it again), never a reason to refuse the register.
//!
//! An entry changes only through [`Register::transition`] (runner disk spec §6.1): its one private `apply` is the only
//! code that writes an entry, and an item's state changes only by `forseti::disk::state::transition`.
//!
//! **How a size gets known.** A read takes time, and what it reads can change meanwhile. So each entry has a change number.
//! [`Register::raise`] is the one function that raises it, for an item that is unread already too, and [`Register::keep`] is
//! the one that writes a size. A read notes the number at its start ([`Register::read_sizes`]). Its size goes on record only if
//! the number is still the same ([`Register::keep_sizes`]); if not, the item stays unread and its event stays owed. The events
//! that raise the number of an item:
//!
//! - It is added: its folder is new, or a build or a job starts to write in one that has an item.
//! - A job uses it, and it is of a kind that jobs write in ([`written_by_jobs`]).
//! - A job that wrote in it ended, however it ended: its part, its folder, its slot, its caches ([`Register::wrote`]).
//! - The checkout of its slot moved to other inputs, or failed on the way ([`super::slot::lease`]).
//! - The runner starts: a job may have ended with no record of it ([`ResultsStep::interrupted`]).
//! - Files in it were removed: the scratch of an ended job.
//! - It is made (`Event::Made`): its folder is whole only then.
//! - Its files move to the trash while it is unread, before the move and after it ([`Register::moved`]), or are set aside.
//! - A join: the parts, the flat folder, and each older flat folder ([`ResultsStep::joined`]).
//! - An item that counted files for it, or shared some with it, goes ([`Register::gone`]).
//! - A flat folder over it is found, or changes between readable and not ([`Register::peers_unread`]).
//!
//! While a job writes, a read gives the bytes so far. They count, so that a limit can be judged while jobs run, and the end of
//! the job raises the number in each case.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use forseti::disk::policy::{DiskPolicy, defaults_kind};
use forseti::disk::state::{self, Event, ItemState, KeptWhy};
use forseti::disk::value;
use forseti::disk::{DiskItem, ItemKind, Measure, Sizing};
use forseti::results::{self as record, Results};
use rustix::fs::FlockOperation;
use serde::{Deserialize, Serialize};

use super::results::is_flat;

/// One change of a register entry: the only way an entry changes ([`Register::transition`]).
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// The item is (or is again) at REL under the runner folder (an image: an empty REL); MAKING: it is being made
    /// (`Making` until `State(Event::Made)`), else it is `Kept`. An item already there keeps its creation time, its
    /// numbers and its state.
    Add {
        item: DiskItem,
        rel: PathBuf,
        making: bool,
    },
    /// A job used it: its last use and its use count. Of a kind that jobs write in, its size too.
    Used,
    /// Its maker says its size ([`Size`]).
    Sized(Size),
    /// Its size may be another one now: it is read again at the next event; until then it is not a size.
    Measuring,
    /// It shares extents with the items of this family (a seed and its clones).
    Family(String),
    /// Making it again costs this many seconds (`max(cpu_s, wall_s)` of the job that made it).
    Cost(f64),
    /// Its state changes (`forseti::disk::state::transition`); `Gone` drops the entry.
    State(Event),
    /// The register forgets it: its folder went outside a removal, or it was never there.
    Forget,
    /// An `image` artifact's podman image (its id) is a part of the item: removed with it (artifact placement §7.1);
    /// the image's id is the artifact's digest.
    Image(String),
    /// An artifact's content digest, as its commit computed it.
    Digest(String),
}

/// What a read of an item's folder found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Size {
    /// The exclusive bytes: what a removal of the item frees at once.
    pub bytes: u64,
    /// The bytes of extents that other files hold too.
    pub shared: u64,
    /// How it was read, or why it could not be.
    pub sizing: Sizing,
}

/// The size that a read of ITEM found, and the item's change number when the read began.
pub(super) struct ReadSize {
    item: DiskItem,
    size: Size,
    as_of: u64,
}

/// The kinds whose folder a job writes in: the start and the end of its use change the size. A part of a result (`Output`) is
/// not one: a job over it only reads it, and the job that made it has the start and the end of its own.
fn written_by_jobs(kind: ItemKind) -> bool {
    matches!(
        kind,
        ItemKind::Slot | ItemKind::BuildDir | ItemKind::Cache | ItemKind::JobFolder
    )
}

/// The register's file under the runner folder.
pub const FILE: &str = "register.json";
const LOCK: &str = "register.lock";
/// The folder under the runner folder that removals rename into (`trash/<n>`) before they empty it.
pub const TRASH: &str = "trash";
/// The folder under the runner folder that holds the job folders (`jobs/<job>.<attempt>`): every child is one.
const JOBS: &str = "jobs";
/// The folder under the runner folder that holds the parts of the results ([`super::results`]).
pub(super) const PARTS: &str = "parts";
const VERSION: u32 = 8;

/// The folders under the runner folder whose children are items, with the depth of the items below each: a cache is
/// `cache/<project>/<trust>/<role>/<name>`, a folder of the old output pool `pool/<project>/<trust>/<role>/<toolchain>/<path>/<n>`. A
/// child that the register does not know is `unknown`, except under `jobs/`, where it is a job folder.
const ITEM_PARENTS: [(&str, usize); 14] = [
    (JOBS, 1),
    ("artifacts", 1),
    ("exports", 1),
    ("imports", 1),
    ("outputs", 1),
    ("slots", 1),
    ("slots-git", 1),
    ("slots-target", 1),
    ("git", 1),
    ("bin", 1),
    ("cache", 4),
    ("pool", 6),
    (PARTS, 1),
    ("telemetry", 1),
];
/// The folders whose items are files (a telemetry day file), not folders.
const FILE_PARENTS: [&str; 1] = ["telemetry"];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Entry {
    item: DiskItem,
    /// Its path under the runner folder; empty for an image (it lives in podman's store).
    rel: PathBuf,
    /// The `measure` round that last sized it (0: never).
    #[serde(default)]
    measured: u64,
    /// The last read of it ended as [`Sizing::Unreadable`]. It stays while the item is `Measuring` again, so the read after
    /// that one says whether anything changed.
    #[serde(default)]
    unreadable: bool,
    /// What making it again costs, seconds; none: not measured.
    #[serde(default)]
    cost_s: Option<f64>,
    /// Decayed use count as of `decayed_at` (a version 1 entry: one use at its last use).
    #[serde(default = "one_use")]
    uses: f64,
    #[serde(default)]
    decayed_at: u64,
    /// Its one state (a version 1 entry: kept, in budget).
    #[serde(default = "in_budget")]
    state: ItemState,
    /// An `image` artifact's podman image (its id): a part of the artifact's item, removed with it (artifact placement
    /// spec §7.1).
    #[serde(default)]
    image: Option<String>,
    /// An artifact's content digest (`sha256:…`), recorded at its commit (artifact placement spec §4).
    #[serde(default)]
    digest: Option<String>,
    /// The register's number of its last use (a higher number is newer; 0: never, or a file that had none).
    #[serde(default)]
    used_seq: u64,
    /// The number of the last event that could change its size ([`Register::raise`]). The register gives each number once, so
    /// an item that was forgotten and made again has another one. 0: none since the file has numbers.
    #[serde(default)]
    changed: u64,
}

fn one_use() -> f64 {
    1.0
}

fn in_budget() -> ItemState {
    ItemState::Kept {
        why: KeptWhy::InBudget,
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct OnDisk {
    version: u32,
    #[serde(default)]
    round: u64,
    /// The entries, each read alone ([`Register::load`]): one of a shape this build does not know stays as it is.
    items: Vec<serde_json::Value>,
    /// The hub's last `disk-policy`. One of an older shape is dropped ([`policy_of_this_shape`]).
    #[serde(default, deserialize_with = "policy_of_this_shape")]
    policy: Option<DiskPolicy>,
    /// The next trash folder's number.
    #[serde(default)]
    trash_next: u64,
    /// The last number given to a use ([`Entry::used_seq`]).
    #[serde(default)]
    use_seq: u64,
    /// The last change number ([`Entry::changed`]).
    #[serde(default)]
    change_seq: u64,
    /// The machine's boot id at the last restart pass ([`crate::sync::guard::restart_on_boot`]): another one at the next
    /// is a reboot, and the reboot rule runs (docs/develop/sleipnir.md, "Known durable"). Empty: none seen yet.
    #[serde(default)]
    boot: String,
    /// What each build made ([`forseti::results`]).
    #[serde(default, deserialize_with = "results_of_this_shape")]
    results: Results,
}

/// The results, or none when they do not fit this build's shape: their folders have no record then, so they go, and what
/// still needs one builds it again.
fn results_of_this_shape<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Results, D::Error> {
    let raw = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(raw).unwrap_or_else(|e| {
        tracing::warn!(error = %e, "the disk register: the results of the builds are of another shape and are dropped");
        Results::default()
    }))
}

/// The stored policy, or none when it does not fit the policy of this build (a runner of an older bundle wrote it,
/// with fewer fields). The policy is the hub's, sent again at each link, so dropping it loses nothing; failing the
/// whole register on it turned every job away (the canary of 2026-12-17: the runner refused each offer, "the disk
/// register does not parse").
fn policy_of_this_shape<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<DiskPolicy>, D::Error> {
    let raw = Option::<serde_json::Value>::deserialize(d)?;
    Ok(raw.and_then(|v| match serde_json::from_value(v) {
        Ok(p) => Some(p),
        Err(e) => {
            tracing::warn!(error = %e, "the disk register: its stored policy is of an older shape and is dropped until the hub sends it again");
            None
        }
    }))
}

/// The register of runner folder `root`.
pub struct Register {
    root: PathBuf,
    entries: BTreeMap<String, Entry>,
    round: u64,
    policy: Option<DiskPolicy>,
    trash_next: u64,
    use_seq: u64,
    change_seq: u64,
    boot: String,
    results: Results,
    /// The version the file had when it was read, when a newer build wrote it (a downgrade): written back as it was,
    /// so the newer build still reads its own file.
    seen: u32,
    /// The entries of a shape this build does not know (a newer build wrote them): kept as they are, and written back.
    foreign: Vec<serde_json::Value>,
}

fn io_err(what: &str, e: impl Into<io::Error>) -> villa::Error {
    let e = e.into();
    villa::Error::io(format!("the disk register: {what}: {e}")).with_source(e)
}

/// REL is a plain relative path (no `..`, no root, not empty).
fn plain(rel: &Path) -> bool {
    rel.components().next().is_some() && rel.components().all(|c| matches!(c, Component::Normal(_)))
}

impl Register {
    /// The register of ROOT as on disk (none yet: empty).
    pub fn open(b: &saman::Blocking, root: &Path) -> villa::Result<Register> {
        let mut r = Register {
            root: root.to_path_buf(),
            entries: BTreeMap::new(),
            round: 0,
            policy: None,
            trash_next: 0,
            use_seq: 0,
            change_seq: 0,
            boot: String::new(),
            results: Results::default(),
            seen: VERSION,
            foreign: Vec::new(),
        };
        // a register of an older version is stepped forward under its lock and written at once
        if r.load(b)? {
            r.change(b, |_| Ok(()))?;
        }
        r.sweep_sources(b)?;
        Ok(r)
    }

    /// The register as on disk. A version 1 register is read forward: each entry `Kept` in budget, one use as of its
    /// last use, no cost. A version 1 or 2 register takes the artifact step ([`Register::step_variants`]). Returns
    /// whether it was an older version (the next write is the current one).
    fn load(&mut self, b: &saman::Blocking) -> villa::Result<bool> {
        let text = match eitri::read_string(
            b,
            std::path::Path::new(&self.root.join(FILE)),
            eitri::SMALL_FILE,
        ) {
            Err(eitri::FsError::Io(e)) if e.kind() == io::ErrorKind::NotFound => {
                let d = OnDisk::default();
                self.entries.clear();
                self.round = d.round;
                self.policy = d.policy;
                self.trash_next = d.trash_next;
                self.use_seq = d.use_seq;
                self.change_seq = d.change_seq;
                self.boot = d.boot;
                self.results = d.results;
                self.seen = VERSION;
                self.foreign.clear();
                return Ok(false);
            }
            r => r.map_err(|e| io_err("read", e))?,
        };
        let d: OnDisk = serde_json::from_str(&text).map_err(|e| {
            villa::Error::invalid(format!("the disk register {FILE} does not parse: {e}"))
        })?;
        if d.version == 0 {
            return Err(villa::Error::invalid(format!(
                "the disk register is version 0, not 1 to {VERSION}"
            )));
        }
        // a newer build wrote it (this is a downgrade): what this build reads, it reads; the rest stays as it is, and
        // the version stays, so the newer build reads its own file again. Refusing the file would turn every job away.
        if d.version > VERSION {
            tracing::warn!(
                version = d.version,
                "the disk register is of a newer build: read as far as this build can, the rest kept"
            );
        }
        self.seen = d.version.max(VERSION);
        let v1 = d.version == 1;
        self.round = d.round;
        self.policy = d.policy;
        self.trash_next = d.trash_next;
        self.use_seq = d.use_seq;
        self.change_seq = d.change_seq;
        self.boot = d.boot;
        self.results = d.results;
        self.entries.clear();
        self.foreign.clear();
        for raw in d.items {
            match serde_json::from_value::<Entry>(raw.clone()) {
                Ok(mut e) => {
                    if v1 {
                        e.decayed_at = e.item.last_used;
                    }
                    self.entries.insert(e.item.id.clone(), e);
                }
                Err(e) => {
                    tracing::warn!(error = %e, "the disk register: an entry of a shape this build does not know is kept as it is");
                    self.foreign.push(raw);
                }
            }
        }
        let old = d.version < VERSION;
        if old {
            self.step_variants(b);
        }
        Ok(old)
    }

    /// The version 3 step (artifact placement spec §9.1, §7.1), idempotent, so a crash part way through is finished
    /// by the next open: a `fetch` artifact's gate and author items become one `any` item (the gate's build kept, the
    /// other folder removed); an `image` artifact's podman image, read from its record, becomes a part of its item and
    /// its own `image:<id>` item goes.
    fn step_variants(&mut self, b: &saman::Blocking) {
        use forseti::artifact::{Variant, item_id, parse_item_id};
        // (project, kind, key) of each artifact entry, read from its id and its folder's name
        let of = |e: &Entry| {
            let (variant, project, key) = parse_item_id(&e.item.id)?;
            let name = e.rel.file_name()?.to_str()?;
            let mut it = name.rsplitn(3, '@');
            let (k, kind) = (it.next()?, it.next()?);
            (k == key.0).then(|| (variant, project, kind.to_string(), key))
        };
        let arts: Vec<(String, Variant, String, String, forseti::ArtifactKey)> = self
            .entries
            .values()
            .filter_map(|e| of(e).map(|(v, p, kind, k)| (e.item.id.clone(), v, p, kind, k)))
            .collect();
        for (id, variant, project, kind, key) in &arts {
            match kind.as_str() {
                "fetch" if *variant != Variant::Any => {
                    let any = item_id(Variant::Any, project, key);
                    let gate_here = *variant == Variant::Author
                        && self
                            .entries
                            .contains_key(&item_id(Variant::Gate, project, key));
                    let Some(mut e) = self.entries.remove(id) else {
                        continue;
                    };
                    let from = self.root.join(&e.rel);
                    let to_rel = e.rel.with_file_name(format!(
                        "{}@any@fetch@{}",
                        crate::sync::cache::component(project),
                        key.0
                    ));
                    let to = self.root.join(&to_rel);
                    let keep = !gate_here && !self.entries.contains_key(&any);
                    let moved =
                        if keep && !eitri::fs::present(b, &to) && eitri::fs::present(b, &from) {
                            eitri::rename_dir(b, &from, &to).map_err(|e| e.to_string())
                        } else if eitri::fs::present(b, &from) {
                            eitri::fs::remove_dir_all(b, &from).map_err(|e| e.to_string())
                        } else {
                            Ok(())
                        };
                    if let Err(err) = moved {
                        tracing::warn!(id = %id, error = %err, "the disk register: a fetch folder not moved");
                    }
                    if keep {
                        e.item.id = any.clone();
                        e.rel = to_rel;
                        self.entries.insert(any, e);
                    }
                }
                "image" => {
                    let rec = eitri::read_string(
                        b,
                        &self
                            .root
                            .join(&self.entries[id].rel)
                            .join(crate::artifact::image::RECORD),
                        eitri::SMALL_FILE,
                    )
                    .ok()
                    .and_then(|t| {
                        serde_json::from_str::<crate::artifact::image::Recorded>(&t).ok()
                    });
                    if let Some(rec) = rec {
                        self.entries.remove(&format!("image:{}", rec.id));
                        if let Some(e) = self.entries.get_mut(id) {
                            e.digest = Some(crate::artifact::image::digest_of(&rec.id));
                            e.image = Some(rec.id);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn save(&self, b: &saman::Blocking) -> villa::Result<()> {
        let mut items = Vec::with_capacity(self.entries.len() + self.foreign.len());
        for e in self.entries.values() {
            items.push(
                serde_json::to_value(e)
                    .map_err(|e| villa::Error::internal(format!("the disk register: {e}")))?,
            );
        }
        items.extend(self.foreign.iter().cloned());
        let d = OnDisk {
            version: self.seen,
            round: self.round,
            items,
            policy: self.policy.clone(),
            trash_next: self.trash_next,
            use_seq: self.use_seq,
            change_seq: self.change_seq,
            boot: self.boot.clone(),
            results: self.results.clone(),
        };
        let text = serde_json::to_vec_pretty(&d)
            .map_err(|e| villa::Error::internal(format!("the disk register: {e}")))?;
        eitri::replace_file(
            b,
            std::path::Path::new(&self.root.join(FILE)),
            AsRef::<[u8]>::as_ref(&text),
        )
        .map_err(|e| io_err("write", e))
    }

    /// F on the register read again from disk, written back after, all under the register's lock.
    fn change<T>(
        &mut self,
        b: &saman::Blocking,
        f: impl FnOnce(&mut Register) -> villa::Result<T>,
    ) -> villa::Result<T> {
        eitri::fs::create_dir_all(b, &self.root).map_err(|e| io_err("the runner folder", e))?;
        let lock = eitri::open_lock(b, std::path::Path::new(&self.root.join(LOCK)), 0o600)
            .map_err(|e| io_err("its lock", e))?;
        rustix::fs::flock(&lock, FlockOperation::LockExclusive)
            .map_err(|e| io_err("its lock", e))?;
        self.load(b)?;
        let out = f(self)?;
        self.save(b)?;
        Ok(out)
    }

    /// ITEM, kept at REL under the runner folder (an image: an empty REL). A REL that is not a plain relative path is
    /// refused. An item already there keeps its creation time.
    pub fn add(&mut self, b: &saman::Blocking, item: DiskItem, rel: &Path) -> villa::Result<()> {
        let id = item.id.clone();
        self.transition(
            b,
            &id,
            Change::Add {
                item,
                rel: rel.to_path_buf(),
                making: false,
            },
            epoch_s(),
        )
        .map(|_| ())
    }

    /// Item ID was used at NOW.
    pub fn touch(&mut self, b: &saman::Blocking, id: &str, now: u64) -> villa::Result<()> {
        self.transition(b, id, Change::Used, now).map(|_| ())
    }

    /// Item ID is gone from the register (its bytes were removed, or it was never there).
    pub fn remove(&mut self, b: &saman::Blocking, id: &str) -> villa::Result<()> {
        self.transition(b, id, Change::Forget, epoch_s())
            .map(|_| ())
    }

    /// The one change of an entry (runner disk spec §6.1): C to item ID at NOW, read again from disk, written back after,
    /// under the register's lock. Returns the item's state after it (none when the entry is gone: forgotten, or
    /// `Gone`, whose record is the `evicted` frame's).
    pub fn transition(
        &mut self,
        b: &saman::Blocking,
        id: &str,
        c: Change,
        now: u64,
    ) -> villa::Result<Option<ItemState>> {
        if let Change::Add { item, rel, .. } = &c {
            let image = item.kind == ItemKind::Image;
            if item.id != id || image != rel.as_os_str().is_empty() || (!image && !plain(rel)) {
                return Err(villa::Error::refused(format!(
                    "{}: not a plain path under the runner folder",
                    rel.display()
                )));
            }
        }
        self.change(b, |r| r.apply(id, c, now))
    }

    /// What each build made, as the register was read.
    pub fn results(&self) -> &Results {
        &self.results
    }

    /// F's changes of the results and of their parts' items, all in one write under the register's lock. When F fails,
    /// nothing changes.
    pub(super) fn results_step<T>(
        &mut self,
        b: &saman::Blocking,
        f: impl FnOnce(&mut ResultsStep<'_>) -> villa::Result<T>,
    ) -> villa::Result<T> {
        let out = self.change(b, |r| f(&mut ResultsStep { reg: r }));
        if out.is_err() {
            self.load(b)?;
        }
        out
    }

    /// Removes the source records no entry names, as the register stands under its lock: what a crash between a record's
    /// file and the transition that names it left. A record is looked for as unnamed in the register as read; only when
    /// one is, the lock is taken and the register read again, so a record its writer is about to name is never taken.
    fn sweep_sources(&mut self, b: &saman::Blocking) -> villa::Result<()> {
        let named = |r: &Register| -> std::collections::BTreeSet<String> {
            r.results
                .records()
                .iter()
                .filter_map(|x| match &x.state {
                    record::State::Ready { source, .. } => Some(source.clone()),
                    _ => None,
                })
                .collect()
        };
        let present = |b: &saman::Blocking, r: &Register| -> std::collections::BTreeSet<String> {
            eitri::fs::read_dir(b, r.root.join(super::sources::DIR))
                .map(|rd| {
                    rd.flatten()
                        .map(|e| e.file_name().to_string_lossy().into_owned())
                        .map(|n| n.strip_suffix(".json").map_or(n.clone(), str::to_string))
                        .collect()
                })
                .unwrap_or_default()
        };
        if present(b, self).is_subset(&named(self)) {
            return Ok(());
        }
        eitri::fs::create_dir_all(b, &self.root).map_err(|e| io_err("the runner folder", e))?;
        let lock = eitri::open_lock(b, std::path::Path::new(&self.root.join(LOCK)), 0o600)
            .map_err(|e| io_err("its lock", e))?;
        rustix::fs::flock(&lock, FlockOperation::LockExclusive)
            .map_err(|e| io_err("its lock", e))?;
        self.load(b)?;
        super::sources::sweep(b, &self.root, &named(self));
        Ok(())
    }

    /// The register's one writer of an entry: C to item ID at NOW, on the register as read under its lock.
    fn apply(&mut self, id: &str, c: Change, now: u64) -> villa::Result<Option<ItemState>> {
        if let Change::Add { item, rel, making } = c {
            let mut item = item;
            let there = self.entries.remove(id);
            // a folder added with no bytes has no size yet, and a job starts to write in one that is there
            let unread = match &there {
                Some(_) => written_by_jobs(item.kind) || item.kind == ItemKind::Output,
                None => item.bytes == 0,
            };
            let e = match there {
                Some(mut old) => {
                    item.created = old.item.created;
                    // the size and the family are the register's own: an `Add` does not say them
                    item.bytes = old.item.bytes;
                    item.shared = old.item.shared;
                    item.sizing = old.item.sizing.clone();
                    item.family = old.item.family.clone().or(item.family);
                    item.last_used = item.last_used.max(old.item.last_used);
                    old.item = item;
                    old.rel = rel;
                    old
                }
                None => Entry {
                    decayed_at: item.last_used,
                    item,
                    rel,
                    measured: 0,
                    unreadable: false,
                    changed: 0,
                    cost_s: None,
                    uses: 1.0,
                    image: None,
                    digest: None,
                    used_seq: 0,
                    state: if making {
                        ItemState::Making
                    } else {
                        in_budget()
                    },
                },
            };
            // a folder found before its maker registered it is the item's now, no longer `unknown`
            if e.item.kind != ItemKind::Unknown {
                let rel = e.rel.clone();
                self.entries
                    .retain(|_, u| u.item.kind != ItemKind::Unknown || u.rel != rel);
            }
            let s = e.state.clone();
            self.entries.insert(id.to_string(), e);
            if unread {
                self.raise(id);
            }
            return Ok(Some(s));
        }
        if c == Change::Forget {
            self.gone(id);
            return Ok(None);
        }
        let half_life = |r: &Register, k: ItemKind| {
            r.policy
                .as_ref()
                .map_or_else(|| defaults_kind(k).half_life_s, |p| p.kind(k).half_life_s)
        };
        let Some(kind) = self.entries.get(id).map(|e| e.item.kind) else {
            return Err(villa::Error::not_found(format!(
                "{id} is not in the disk register"
            )));
        };
        if let Change::Sized(size) = c {
            // no read that began while it was made is kept
            self.raise(id);
            self.keep(id, size);
            return Ok(self.state(id));
        }
        let next_use = if c == Change::Used {
            self.use_seq += 1;
            self.use_seq
        } else {
            0
        };
        let half_life_s = half_life(self, kind);
        let Some(e) = self.entries.get_mut(id) else {
            return Ok(None);
        };
        let mut raises = c == Change::Measuring;
        match c {
            Change::Measuring => {}
            Change::Used => {
                e.used_seq = next_use;
                e.item.last_used = e.item.last_used.max(now);
                raises = written_by_jobs(e.item.kind);
                let mut v = value::Entry {
                    item: e.item.clone(),
                    cost_s: e.cost_s,
                    uses: e.uses,
                    decayed_at: e.decayed_at,
                };
                value::used(&mut v, now, half_life_s);
                (e.uses, e.decayed_at) = (v.uses, v.decayed_at);
            }
            Change::Family(f) => e.item.family = Some(f),
            Change::Cost(s) => e.cost_s = Some(s),
            Change::Image(id) => {
                e.digest = Some(crate::artifact::image::digest_of(&id));
                e.image = Some(id);
            }
            Change::Digest(d) => e.digest = Some(d),
            Change::State(ev) => {
                let next = state::transition(&e.state, &ev)?;
                if let ItemState::Gone { .. } = next {
                    self.gone(id);
                    return Ok(None);
                }
                // the folder is whole only when it is made; a read that is on its way may walk a path that the files leave now
                raises = ev == Event::Made
                    || (matches!(next, ItemState::Trashed { .. })
                        && e.item.sizing == Sizing::Measuring);
                e.state = next;
            }
            Change::Add { .. } | Change::Forget | Change::Sized(_) => {}
        }
        let state = e.state.clone();
        if raises {
            self.raise(id);
        }
        Ok(Some(state))
    }

    /// An event that may have changed the size of the item ID: it has a new change number, so no read that is on its way is kept,
    /// and it is read again. The one place that raises the number (the events are in the text of this module). An image has no
    /// folder to read, and an ID that the register does not have is nothing.
    fn raise(&mut self, id: &str) {
        let e = self.entries.get_mut(id);
        if let Some(e) = e.filter(|e| !e.rel.as_os_str().is_empty()) {
            self.change_seq += 1;
            e.changed = self.change_seq;
            e.item.sizing = Sizing::Measuring;
        }
    }

    /// SIZE is the size of the item ID. The one place that writes a size. A flat folder that is found unreadable counts no files for
    /// the parts under it, and one that is read again may; the half folder of a failed join gets its size only in the trash, and
    /// counts files from then on. These parts are read again.
    fn keep(&mut self, id: &str, size: Size) {
        let Some(e) = self.entries.get_mut(id) else {
            return;
        };
        let unreadable = matches!(size.sizing, Sizing::Unreadable { .. });
        let recount = e.unreadable != unreadable || matches!(e.state, ItemState::Trashed { .. });
        e.unreadable = unreadable;
        e.item.bytes = size.bytes;
        e.item.shared = size.shared;
        e.item.sizing = size.sizing;
        e.measured = self.round;
        if recount && is_flat(id) {
            let flat = e.item.clone();
            self.peers_unread(&flat, true);
        }
    }

    /// Jobs that wrote in the items IDS ended: their sizes are read again. An ID that the register does not have is left out.
    pub fn wrote(&mut self, b: &saman::Blocking, ids: &[String]) -> villa::Result<()> {
        if !ids.iter().any(|id| self.entries.contains_key(id)) {
            return Ok(());
        }
        self.change(b, |r| {
            ids.iter().for_each(|id| r.raise(id));
            Ok(())
        })
    }

    /// The files of the item ID moved, and before that [`Register::settled`] gave BEFORE: a read that met the move may have found
    /// none of them. A size that was on record before it stays.
    pub(super) fn moved(
        &mut self,
        b: &saman::Blocking,
        id: &str,
        before: Option<u64>,
    ) -> villa::Result<()> {
        self.change(b, |r| {
            if before.is_none() || r.settled(id) != before {
                r.raise(id);
            }
            Ok(())
        })
    }

    /// The change number of the item ID while its size is on record.
    pub(super) fn settled(&self, id: &str) -> Option<u64> {
        let e = self.entries.get(id)?;
        (e.item.sizing != Sizing::Measuring).then_some(e.changed)
    }

    /// The item ID leaves the register: what it counted for others, or they for it, is read again. A flat folder that never had a
    /// size, as one whose join failed, counted no files for others. One that is unreadable may be the only one now that has the
    /// files of a part that goes.
    fn gone(&mut self, id: &str) {
        let Some(old) = self.entries.remove(id) else {
            return;
        };
        self.peers_unread(&old.item, old.measured > 0);
        let over = |e: &&Entry| e.unreadable && counts_after(&e.item, &old.item);
        let blind: Vec<String> = self
            .entries
            .values()
            .filter(over)
            .map(|e| e.item.id.clone())
            .collect();
        blind.iter().for_each(|id| self.raise(id));
    }

    /// What a change of OLD is for the others: the files an artifact copy and the blob store hold by hard link count at
    /// the one holder that is left, the extents a clone family shared with it, and the files that a flat folder counted for
    /// the parts under it. Their sizes are read again at the next event; until then they are no size. COUNTS: OLD is a flat
    /// folder that counts files for others, or did.
    fn peers_unread(&mut self, old: &DiskItem, counts: bool) {
        let linked = |k: ItemKind| matches!(k, ItemKind::Artifact | ItemKind::Blobs);
        let peer = |i: &DiskItem| {
            (linked(old.kind) && linked(i.kind))
                || (old.family.is_some() && i.family == old.family)
                || (counts && i.kind == ItemKind::Output && counts_after(old, i))
        };
        let items = self.entries.values().map(|e| &e.item);
        let ids: Vec<String> = items.filter(|i| peer(i)).map(|i| i.id.clone()).collect();
        ids.iter().for_each(|id| self.raise(id));
    }

    /// The podman image that is a part of artifact item ID (an `image` artifact's), none for any other item.
    pub fn image_of(&self, id: &str) -> Option<String> {
        self.entries.get(id).and_then(|e| e.image.clone())
    }

    /// Whether an entry other than EXCEPT owns the podman image IMG (a bare id or `sha256:<id>`): an artifact, an import
    /// or a job folder that names it, or the `image:<id>` item that holds it alone (runner disk owners design, R4).
    pub fn image_owned_besides(&self, img: &str, except: &str) -> bool {
        let bare = |s: &str| {
            let s = s.trim();
            s.strip_prefix("sha256:").unwrap_or(s).to_string()
        };
        let want = bare(img);
        let alone = format!("image:{want}");
        self.entries.iter().any(|(id, e)| {
            id != except && (*id == alone || e.image.as_deref().is_some_and(|i| bare(i) == want))
        })
    }

    /// Artifact item ID's content digest as its commit recorded it; none when it was not recorded.
    pub fn digest_of(&self, id: &str) -> Option<String> {
        self.entries.get(id).and_then(|e| e.digest.clone())
    }

    /// The number of item ID's last use: the register's one record of which item was used last (a higher number is newer;
    /// 0: never used, or an item an older file wrote).
    pub fn used_seq(&self, id: &str) -> u64 {
        self.entries.get(id).map_or(0, |e| e.used_seq)
    }

    /// Item ID's state.
    pub fn state(&self, id: &str) -> Option<ItemState> {
        self.entries.get(id).map(|e| e.state.clone())
    }

    /// Every item's id and state, by id: what a restart reads (spec §6.4).
    pub fn states(&self) -> Vec<(String, ItemState)> {
        self.entries
            .iter()
            .map(|(id, e)| (id.clone(), e.state.clone()))
            .collect()
    }

    /// Every item with the numbers its value reads, as the plan takes them.
    pub fn entries(&self) -> Vec<value::Entry> {
        self.entries
            .values()
            .map(|e| value::Entry {
                item: e.item.clone(),
                cost_s: e.cost_s,
                uses: e.uses,
                decayed_at: e.decayed_at,
            })
            .collect()
    }

    /// Each item that has a folder, and its path under the runner folder.
    pub fn folders(&self) -> Vec<(String, PathBuf)> {
        self.entries
            .iter()
            .filter(|(_, e)| !e.rel.as_os_str().is_empty())
            .map(|(id, e)| (id.clone(), e.rel.clone()))
            .collect()
    }

    /// The items at rest (`Kept`) with their numbers: what a pass may plan.
    pub fn kept(&self) -> Vec<value::Entry> {
        self.entries()
            .into_iter()
            .filter(|e| matches!(self.state(&e.item.id), Some(ItemState::Kept { .. })))
            .collect()
    }

    /// The policy the hub sent last (none: the runner resolves the built-in one).
    pub fn policy(&self) -> Option<DiskPolicy> {
        self.policy.clone()
    }

    /// The policy the passes keep on a disk of TOTAL bytes under ROLE: the hub's last one, else the built-in one
    /// resolved here, so a runner that never heard from a hub keeps its disk (runner disk spec §9, Review Focus 1).
    pub fn policy_or_builtin(&self, total: u64, role: forseti::MachineRole) -> DiskPolicy {
        self.policy.clone().unwrap_or_else(|| {
            forseti::disk::policy::resolve(total, role, &Default::default(), Default::default()).0
        })
    }

    /// Keeps POLICY (the hub's `disk-policy`) for the passes, across restarts.
    pub fn set_policy(&mut self, b: &saman::Blocking, policy: &DiskPolicy) -> villa::Result<()> {
        self.change(b, |r| {
            r.policy = Some(policy.clone());
            Ok(())
        })
    }

    /// The machine's boot id at the last restart pass (empty: none seen yet).
    pub fn boot(&self) -> &str {
        &self.boot
    }

    /// BOOT is the machine's boot id now: the restart pass that ran on it ended.
    pub fn set_boot(&mut self, b: &saman::Blocking, boot: &str) -> villa::Result<()> {
        let boot = boot.to_string();
        self.change(b, move |r| {
            r.boot = boot.clone();
            Ok(())
        })
    }

    /// The number of the next `disk` report at NOW_MS (epoch milliseconds): above every one this register gave, a
    /// restart included, and kept ([`next_round`]).
    pub fn next_round(&mut self, b: &saman::Blocking, now_ms: u64) -> villa::Result<u64> {
        self.change(b, |r| {
            r.round = next_round(r.round, now_ms);
            Ok(r.round)
        })
    }

    /// A trash folder name no removal has used: `trash/<n>`, past both the counter and the highest `trash/<n>` on disk.
    /// The counter alone is not enough when the register and the trash folder come from different moments: a copy of
    /// the runner root while a `serve` ran (desktop, 2026-12-20: rsync copied `register.json` before `trash/`, a guard
    /// pass trashed items in between, and `trash/4107` was given twice; the second rename met the first's files).
    pub fn next_trash(&mut self, b: &saman::Blocking) -> villa::Result<String> {
        self.change(b, |r| {
            let on_disk = eitri::fs::read_dir(b, r.root.join(TRASH))
                .map(|rd| {
                    rd.flatten()
                        .filter_map(|e| e.file_name().to_str()?.parse::<u64>().ok())
                        .max()
                })
                .unwrap_or(None);
            let n = on_disk.map_or(r.trash_next, |m| r.trash_next.max(m + 1));
            r.trash_next = n + 1;
            Ok(format!("{TRASH}/{n}"))
        })
    }

    /// Every item, by id.
    pub fn items(&self) -> Vec<DiskItem> {
        self.entries.values().map(|e| e.item.clone()).collect()
    }

    /// Item ID and its path under the runner folder.
    pub fn get(&self, id: &str) -> Option<(DiskItem, PathBuf)> {
        self.entries
            .get(id)
            .map(|e| (e.item.clone(), e.rel.clone()))
    }

    /// The runner folder.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The p95 (nearest rank) of the sizes `measure` found for the items of KIND, bytes; 0 when none was measured.
    /// The slot limit reads the slot and build-dir sizes here, never `du` ([`super::slot::slot_limit`]).
    pub fn p95(&self, kind: ItemKind) -> u64 {
        let mut v: Vec<u64> = self
            .entries
            .values()
            .filter(|e| e.item.kind == kind && e.item.bytes > 0)
            .map(|e| e.item.bytes)
            .collect();
        v.sort_unstable();
        match (v.len() * 95).div_ceil(100) {
            0 => 0,
            rank => v[rank - 1],
        }
    }

    /// Reads the size of every item whose size is not known (`Measuring`: made, or written by a job since), at the item's
    /// own event (a job's end, a start, a removal in its family), never on a clock. Items go one by one until BUDGET has
    /// passed on the installed clock (`stund::now`); the first item always goes, so each call makes progress and a later
    /// call finishes the rest. Returns how many it read.
    ///
    /// A folder is read by its extent map ([`eitri::tree_extents`]): the exclusive bytes are the item's `bytes` and the
    /// shared ones its `shared`. A filesystem with no extent map gives the allocated blocks and nothing shared
    /// ([`Measure::Blocks`]). A walk that reaches its bound ([`ITEM_BUDGET`], [`ITEM_EXTENTS`]) ends as `Unreadable`, with the
    /// blocks it could count: the item is no longer `Measuring`, and a pass may remove it.
    ///
    /// A file that a flat folder and the parts under it hold is counted once, at the flat folder ([`counts_after`]), when the
    /// size of the flat folder is known: so the flat folders are read first, the last one before the others. A size that is
    /// read makes no total by itself: that is known when no item is `Measuring` ([`forseti::disk::freed::all_read`]). The
    /// caller asks again until this reads nothing.
    pub fn measure(&mut self, b: &saman::Blocking, budget: Duration) -> usize {
        self.try_measure(b, budget).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "the disk register: sizes not kept");
            0
        })
    }

    /// [`Register::measure`]; an error when the sizes that it read are not on record.
    pub fn try_measure(&mut self, b: &saman::Blocking, budget: Duration) -> villa::Result<usize> {
        let read = self.read_sizes(b, budget);
        self.keep_sizes(b, read)
    }

    /// The items that count for the total and whose size is not read, by id. Empty: the total is known.
    pub fn unread(&self) -> BTreeSet<String> {
        let items = self.entries.values().map(|e| &e.item);
        items
            .filter(|i| !forseti::disk::freed::all_read([*i]))
            .map(|i| i.id.clone())
            .collect()
    }

    /// The reads of [`Register::measure`]: they change nothing.
    pub(super) fn read_sizes(&self, b: &saman::Blocking, budget: Duration) -> Vec<ReadSize> {
        let start = stund::now();
        let mut pending: Vec<&Entry> = self
            .entries
            .values()
            .filter(|e| e.item.sizing == Sizing::Measuring && !e.rel.as_os_str().is_empty())
            .filter(|e| !self.being_joined(b, e))
            .collect();
        pending.sort_by_key(|e| {
            let flat = is_flat(&e.item.id).then_some((e.item.created, &e.item.id));
            std::cmp::Reverse(flat)
        });
        let mut held: BTreeMap<PathBuf, eitri::FilesSeen> = BTreeMap::new();
        let mut read: Vec<ReadSize> = Vec::new();
        for e in pending {
            if !read.is_empty() && stund::now().saturating_sub(start) >= budget {
                break;
            }
            let elsewhere = self.counted_elsewhere(b, &e.item, &read);
            let seen = (e.item.kind == ItemKind::Output).then(|| {
                let mut seen = eitri::FilesSeen::default();
                for rel in elsewhere {
                    let files = held
                        .entry(rel.clone())
                        .or_insert_with(|| files_in(b, &self.root.join(rel)));
                    seen.extend(files);
                }
                seen
            });
            let size = read_size(b, &self.root.join(self.place(b, e)), e.item.kind, seen);
            read.push(ReadSize {
                item: e.item.clone(),
                size,
                as_of: e.changed,
            });
        }
        read
    }

    /// Whether E is a flat folder that a join still fills: it is at rest, no result has it, and it is not closed. It has no size
    /// until then: one that was read now would be too low. The half folder of a failed join that is in the trash is no longer one.
    fn being_joined(&self, b: &saman::Blocking, e: &Entry) -> bool {
        matches!(e.state, ItemState::Kept { .. })
            && is_flat(&e.item.id)
            && super::results::part_of(&e.item.id).is_some_and(|p| {
                !self.results.parts().contains(&p)
                    && !super::results::is_closed(b, &self.root.join(&e.rel))
            })
    }

    /// Where the files of E are, under the runner folder: at its path, or in the trash folder that its removal moved them to.
    fn place(&self, b: &saman::Blocking, e: &Entry) -> PathBuf {
        match &e.state {
            ItemState::Trashed { trash, .. } if !eitri::fs::present(b, self.root.join(&e.rel)) => {
                PathBuf::from(trash)
            }
            _ => e.rel.clone(),
        }
    }

    /// Where the flat folders are that count the files that they and ITEM hold both: those whose size is known, here or in READ, the
    /// sizes read since.
    fn counted_elsewhere(
        &self,
        b: &saman::Blocking,
        item: &DiskItem,
        read: &[ReadSize],
    ) -> Vec<PathBuf> {
        if item.kind != ItemKind::Output {
            return vec![];
        }
        let known = |f: &DiskItem| {
            let now = read.iter().find(|r| r.item.id == f.id);
            let sizing = now.map_or(&f.sizing, |r| &r.size.sizing);
            matches!(sizing, Sizing::Known { .. })
        };
        let flats = self.entries.values();
        flats
            .filter(|f| counts_after(&f.item, item) && known(&f.item))
            .map(|f| self.place(b, f))
            .collect()
    }

    /// READ goes on record, in its order: the flat folders come before what they count for. The size of an item whose change
    /// number is another one now is not kept, and with a flat folder's the sizes that went by it are not. Returns how many sizes
    /// were read. An error: the register could not be written, so nothing is nearer to a known total.
    pub(super) fn keep_sizes(
        &mut self,
        b: &saman::Blocking,
        read: Vec<ReadSize>,
    ) -> villa::Result<usize> {
        let n = read.len();
        if n == 0 {
            return Ok(0);
        }
        let done = self.change(b, |r| {
            r.round += 1;
            let mut lost: Vec<DiskItem> = vec![];
            for ReadSize { item, size, as_of } in read {
                let same = r.entries.get(&item.id).is_some_and(|e| {
                    e.item.sizing == Sizing::Measuring
                        && e.changed == as_of
                        && !lost.iter().any(|f| counts_after(f, &item))
                });
                if same {
                    r.keep(&item.id, size);
                } else if is_flat(&item.id) {
                    lost.push(item);
                }
            }
            Ok(())
        });
        done.map(|()| n)
    }

    /// The items whose every folder is gone from the runner folder, as the register stands: not an image, not an unknown
    /// item, and only one at rest, held or planned (an item being made or removed keeps its record: its restart reads it,
    /// spec §6.4). A folder that cannot be read counts as there.
    fn gone_ids(&self, b: &saman::Blocking) -> Vec<String> {
        self.entries
            .values()
            .filter(|e| {
                !e.rel.as_os_str().is_empty()
                    && e.item.kind != ItemKind::Unknown
                    && matches!(
                        e.state,
                        ItemState::Kept { .. } | ItemState::Held { .. } | ItemState::Doomed { .. }
                    )
                    && covered(&e.item, &e.rel).iter().all(|p| {
                        matches!(
                            eitri::fs::symlink_metadata(b, self.root.join(p)),
                            Err(ref err) if err.kind() == std::io::ErrorKind::NotFound
                        )
                    })
                    // R1: the entry comes before the folder; a live maker holds its lock from before the entry until the
                    // folder's own claim, so an entry being made is not gone (the kernel drops the lock with its holder)
                    && !super::guard::claim_live(b, self, &e.item.id)
            })
            .map(|e| e.item.id.clone())
            .collect()
    }

    /// Items whose folders are all gone leave the register (0 bytes freed, nothing learned): what the register holds
    /// for a folder that is not there is stale, and a quota must never count it. The one writer is [`Register::change`].
    /// The guard calls it before it plans, and a start calls it, so a moved or emptied runner folder is read at once.
    /// Returns the ids dropped.
    pub fn forget_gone(&mut self, b: &saman::Blocking) -> Vec<String> {
        let now = epoch_s();
        let r = self.change(b, |r| {
            let gone = r.gone_ids(b);
            for id in &gone {
                r.apply(id, Change::Forget, now)?;
            }
            Ok(gone)
        });
        r.unwrap_or_else(|e| {
            tracing::warn!(error = %e, "the disk register: gone items not dropped");
            vec![]
        })
    }

    /// The folders under the runner folder where items live that the register does not know: each is added as an
    /// `unknown` item (reported and kept: only the one-time prune removes those) and returned, except a folder under
    /// `jobs/`, which joins as a job folder, and one under `git/`, which joins as a mirror, each last used at its mtime
    /// (and replacing an `unknown` item of it). This is the one
    /// writer of what the folder holds unregistered. Items whose folder is
    /// gone leave the register (the hub hears the whole item set, so no list of them is kept). A link is never followed or listed.
    pub fn reconcile(&mut self, b: &saman::Blocking) -> Vec<PathBuf> {
        let now = epoch_s();
        let machine = String::new();
        let mut found: Vec<PathBuf> = Vec::new();
        for (p, depth) in ITEM_PARENTS {
            let files = FILE_PARENTS.contains(&p);
            let mut level = vec![PathBuf::from(p)];
            for _ in 0..depth {
                level = level
                    .iter()
                    .flat_map(|c| children(b, &self.root, c, files))
                    .collect();
            }
            found.extend(level);
        }
        let root = self.root.clone();
        let r = self.change(b, move |r| {
            let known: std::collections::BTreeSet<PathBuf> = r
                .entries
                .values()
                .filter(|e| e.item.kind != ItemKind::Unknown)
                .flat_map(|e| covered(&e.item, &e.rel))
                .collect();
            for id in r.gone_ids(b) {
                r.apply(&id, Change::Forget, now)?;
            }
            // an unknown folder someone removed since leaves too
            let stale: Vec<String> = r
                .entries
                .values()
                .filter(|e| {
                    e.item.kind == ItemKind::Unknown
                        && eitri::fs::symlink_metadata(b, root.join(&e.rel)).is_err()
                })
                .map(|e| e.item.id.clone())
                .collect();
            for id in &stale {
                r.apply(id, Change::Forget, now)?;
            }
            let mut unknown = Vec::new();
            for rel in found {
                if known.contains(&rel) {
                    continue;
                }
                // a folder under `jobs/` is a job folder: the admission records a job's folder before it makes it, so
                // one that no item covers is no live job's. It joins (an `unknown` item of it is replaced) last used at
                // its own time, and the guard ends it by the job folder's keep (desktop, 2026-12-22: health-check folders
                // of 12-09 to 12-14 stood as `unknown`, which no rule removes; a copy of the runner root left 9 more).
                // A folder under `git/` is a mirror in the same way (`mirror::register` records each one it makes): it
                // joins as `mirror:<name>`, last used at its own time, and the mirror kind's `max-age` frees one that no
                // job used since (desktop, 2026-12-22: 53 old fixture mirrors `git/<lang>-<hash>` stood as `unknown`)
                let folded = if rel.starts_with(JOBS) {
                    Some((ItemKind::JobFolder, rel.display().to_string()))
                } else if rel.starts_with("git") {
                    rel.file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| (ItemKind::Mirror, format!("mirror:{n}")))
                } else if rel.starts_with(PARTS) {
                    // a start that did not reach the register left it: no result names it, so the next sweep takes it
                    rel.file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| (ItemKind::Output, super::results::item_id(n)))
                } else {
                    None
                };
                if let Some((kind, id)) = folded {
                    let at = eitri::fs::symlink_metadata(b, root.join(&rel))
                        .ok()
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map_or(now, |d| d.as_secs());
                    let item = DiskItem {
                        id: id.clone(),
                        kind,
                        owner: String::new(),
                        machine: machine.clone(),
                        bytes: 0,
                        last_used: at,
                        created: at,
                        name: None,
                        budget_bytes: None,
                        shared: 0,
                        family: None,
                        sizing: Default::default(),
                        trust: forseti::JobTrust::Private,
                    };
                    let add = Change::Add {
                        item: item.clone(),
                        rel: rel.clone(),
                        making: false,
                    };
                    r.apply(&id, add, now)?;
                    // a flat folder that the register did not know has files of the parts under it
                    if is_flat(&id) {
                        r.peers_unread(&item, true);
                    }
                    let was = format!("unknown:{}", rel.display());
                    if r.entries.contains_key(&was) {
                        r.apply(&was, Change::Forget, now)?;
                    }
                    continue;
                }
                let id = format!("unknown:{}", rel.display());
                if !r.entries.contains_key(&id) {
                    let item = DiskItem {
                        id: id.clone(),
                        kind: ItemKind::Unknown,
                        owner: String::new(),
                        machine: machine.clone(),
                        bytes: 0,
                        last_used: now,
                        created: now,
                        name: None,
                        budget_bytes: None,
                        shared: 0,
                        family: None,
                        sizing: Default::default(),
                        trust: forseti::JobTrust::PrivateKeys,
                    };
                    let add = Change::Add {
                        item,
                        rel: rel.clone(),
                        making: false,
                    };
                    r.apply(&id, add, now)?;
                }
                unknown.push(rel);
            }
            Ok(unknown)
        });
        match r {
            Ok(unknown) => unknown,
            Err(e) => {
                tracing::warn!(error = %e, "the disk register: not reconciled");
                vec![]
            }
        }
    }
}

/// The register inside one [`Register::results_step`].
pub(super) struct ResultsStep<'a> {
    reg: &'a mut Register,
}

impl ResultsStep<'_> {
    pub fn results(&self) -> &Results {
        &self.reg.results
    }

    /// E to the results ([`Results::transition`]).
    pub fn event(&mut self, e: &record::Event) -> villa::Result<()> {
        self.reg.results.transition(e)
    }

    /// Whether the register has the item ID, also one whose files are in the trash.
    pub fn knows(&self, id: &str) -> bool {
        self.reg.entries.contains_key(id)
    }

    /// C to the item ID.
    pub fn item(&mut self, id: &str, c: Change) -> villa::Result<()> {
        self.reg.apply(id, c, epoch_s()).map(|_| ())
    }

    /// A job that wrote in the item ID ended ([`Register::wrote`]).
    pub fn wrote(&mut self, id: &str) {
        self.reg.raise(id);
    }

    /// The runner starts, and a job may have ended with no record of it: the sizes of all that jobs write in are read again. A
    /// closed part is written by none; one with no change number has a size from a build of drgnx that had not this rule.
    pub fn interrupted(&mut self, b: &saman::Blocking) {
        let open = |e: &Entry| {
            super::results::part_of(&e.item.id).is_some()
                && (e.changed == 0
                    || !super::results::is_closed(b, &self.reg.root.join(self.reg.place(b, e))))
        };
        let all = self.reg.entries.values();
        let ids: Vec<String> = all
            .filter(|e| written_by_jobs(e.item.kind) || open(e))
            .map(|e| e.item.id.clone())
            .collect();
        ids.iter().for_each(|id| self.reg.raise(id));
    }

    /// FLAT holds the files of the parts FROM now: the sizes of these parts, of FLAT and of each older flat folder, which may
    /// hold some of these files too, are read again.
    pub fn joined(&mut self, flat: &record::Part, from: &[record::Part]) {
        let flat = super::results::item_id(&flat.0);
        let mut ids: Vec<String> = from.iter().map(|p| super::results::item_id(&p.0)).collect();
        if let Some((new, _)) = self.reg.get(&flat) {
            let items = self.reg.entries.values().map(|e| &e.item);
            let older = items.filter(|i| is_flat(&i.id) && counts_after(&new, i));
            ids.extend(older.map(|i| i.id.clone()));
        }
        ids.push(flat);
        ids.iter().for_each(|id| self.reg.raise(id));
    }

    /// The digest of the source record S, written before a result names it.
    pub fn source(&self, b: &saman::Blocking, s: &super::sources::Source) -> villa::Result<String> {
        super::sources::put(b, &self.reg.root, s)
    }
}

/// The number of the next `disk` report after LAST: it grows with each one, and a restarted runner starts above any it
/// sent before (NOW_MS, the time in milliseconds, is the floor), so the hub never takes a new runner's report for an
/// old one.
pub fn next_round(last: u64, now_ms: u64) -> u64 {
    if now_ms > last { now_ms } else { last + 1 }
}

/// Now in epoch seconds, on the installed clock.
pub fn epoch_s() -> u64 {
    stund::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The folders an item stands for: a slot is its checkout and its git dir.
fn covered(item: &DiskItem, rel: &Path) -> Vec<PathBuf> {
    let mut out = vec![rel.to_path_buf()];
    if item.kind == ItemKind::Slot
        && let Ok(id) = rel.strip_prefix("slots")
    {
        out.push(Path::new("slots-git").join(id));
    }
    out
}

/// The real folders (never links) in ROOT/REL, with FILES its regular files too, as paths under ROOT; none when it
/// isn't there.
fn children(b: &saman::Blocking, root: &Path, rel: &Path, files: bool) -> Vec<PathBuf> {
    let Ok(rd) = eitri::fs::read_dir(b, root.join(rel)) else {
        return vec![];
    };
    let mut out: Vec<PathBuf> = rd
        .flatten()
        .filter(|e| {
            e.file_type()
                .is_ok_and(|t| t.is_dir() || (files && t.is_file()))
        })
        .map(|e| rel.join(e.file_name()))
        .collect();
    out.sort();
    out
}

/// Whether A is a flat folder that counts the files that it and B hold both: a flat folder is made of links to the files of
/// older parts, and of two flat folders the later one counts.
fn counts_after(a: &DiskItem, b: &DiskItem) -> bool {
    is_flat(&a.id) && (a.created, true, &a.id) > (b.created, is_flat(&b.id), &b.id)
}

/// The files in the folder AT. A walk that ends early leaves some out: they count two times, which is too high, never too low.
fn files_in(b: &saman::Blocking, at: &Path) -> eitri::FilesSeen {
    let start = stund::now();
    let out_of_time = || stund::now().saturating_sub(start) >= ITEM_BUDGET;
    let mut seen = eitri::FilesSeen::default();
    if let Err(e) = eitri::tree_blocks_once(b, at, &out_of_time, &mut seen) {
        tracing::warn!(at = %at.display(), error = %e, "the disk register: the files of a flat folder");
    }
    seen
}

/// The time one folder's read may take, on the installed clock (a read that needs more ends as `Unreadable`).
pub const ITEM_BUDGET: Duration = Duration::from_secs(30);
/// The extents one folder's read may count (a read that needs more ends as `Unreadable`).
pub const ITEM_EXTENTS: u64 = 5_000_000;

/// The size of the folder AT of an item of KIND. SEEN: each file counts once, and one that it has counts elsewhere (none: a
/// file counts at each name). Always a size, never a wait: a read that cannot finish is `Unreadable`.
fn read_size(
    b: &saman::Blocking,
    at: &Path,
    kind: ItemKind,
    seen: Option<eitri::FilesSeen>,
) -> Size {
    let once = seen.clone();
    read_size_by(b, at, kind, seen, &|out_of_time| match &once {
        Some(seen) => eitri::tree_extents_once(at, ITEM_EXTENTS, out_of_time, &mut seen.clone()),
        None => eitri::tree_extents(at, ITEM_EXTENTS, out_of_time),
    })
}

/// The walk of a folder's extent map, until its argument says that its time is over.
type ExtentWalk<'a> = &'a dyn Fn(&dyn Fn() -> bool) -> io::Result<eitri::Extents>;

/// [`read_size`] with its walk of the extent map.
fn read_size_by(
    b: &saman::Blocking,
    at: &Path,
    kind: ItemKind,
    seen: Option<eitri::FilesSeen>,
    extents: ExtentWalk<'_>,
) -> Size {
    // each walk has a time of its own
    let bound = || {
        let start = stund::now();
        move || stund::now().saturating_sub(start) >= ITEM_BUDGET
    };
    let blocks = |sizing: Sizing, links: Option<eitri::Links>| {
        let out_of_time = bound();
        let walk = match (links, &seen) {
            (Some(l), _) => eitri::tree_blocks_links(b, at, &out_of_time, l),
            (None, Some(seen)) => eitri::tree_blocks_once(b, at, &out_of_time, &mut seen.clone()),
            (None, None) => eitri::tree_blocks(b, at, &out_of_time),
        };
        match walk {
            Ok(s) if s.complete => Size {
                bytes: s.bytes,
                shared: 0,
                sizing,
            },
            Ok(s) => Size {
                bytes: s.bytes,
                shared: 0,
                sizing: Sizing::Unreadable {
                    why: "the walk took longer than its bound".into(),
                },
            },
            Err(e) => Size {
                bytes: 0,
                shared: 0,
                sizing: Sizing::Unreadable {
                    why: format!("the walk failed: {e}"),
                },
            },
        }
    };
    let by_blocks = Sizing::Known {
        measure: Measure::Blocks,
    };
    // each byte is counted once, at the holder that its removal frees (disk budget, option B): a file that a copy and its
    // blob alone hold (link count 2, or 1) is the copy's; a file of two copies or more (link count 3 and up) and a blob
    // that no copy holds (link count 1) are the store's. A copy's size is what its removal frees.
    match kind {
        ItemKind::Artifact => blocks(by_blocks, Some(eitri::Links::UpTo(2))),
        ItemKind::Blobs => blocks(by_blocks, Some(eitri::Links::Except(2))),
        _ => match extents(&bound()) {
            Ok(e) if e.complete && e.mapped => Size {
                bytes: e.exclusive,
                shared: e.shared,
                sizing: Sizing::Known {
                    measure: Measure::Extents,
                },
            },
            // no extent map here, or the map walk did not finish: the allocated blocks (a walk of its own, with its own
            // bound); a map walk that stopped on its bound says so
            Ok(e) if e.mapped => {
                let mut s = blocks(by_blocks, None);
                s.sizing = Sizing::Unreadable {
                    why: "the extent walk reached its bound".into(),
                };
                s
            }
            _ => blocks(by_blocks, None),
        },
    }
}

/// The bytes PATH takes on the disk: `st_blocks` × 512 of it and everything under it, no link followed.
pub fn blocks_bytes(b: &saman::Blocking, path: &Path) -> u64 {
    eitri::tree_blocks(b, path, &|| false).map_or(0, |s| s.bytes)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use forseti::JobTrust;
    use std::sync::atomic::{AtomicU64, Ordering};

    pub(crate) fn item(id: &str, kind: ItemKind) -> DiskItem {
        DiskItem {
            id: id.into(),
            kind,
            owner: "alpha".into(),
            machine: "m".into(),
            bytes: 0,
            last_used: 100,
            created: 100,
            name: None,
            budget_bytes: None,
            shared: 0,
            family: None,
            sizing: Default::default(),
            trust: JobTrust::Private,
        }
    }

    /// [D] tmpfs root (artifact placement spec §9.1, §7.1): a version 2 register is read forward once: a `fetch`
    /// artifact's two role items fold into one `any` item and folder, an image artifact's podman image becomes a part
    /// of its artifact item (no `image:` item of its own), and the rest stay as they were. A second open changes nothing.
    #[test]
    fn the_register_step_renames_ids_and_folders() {
        saman::entry(|b| {
            use crate::artifact::image::{RECORD, Recorded};
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            let (kf, ki, kc) = ("f".repeat(64), "1".repeat(64), "c".repeat(64));
            let image_id = "a".repeat(64);
            let mut r = Register::open(b, root).unwrap();
            let mut art = |id: String, folder: String, file: (&str, String)| {
                let rel = PathBuf::from("artifacts").join(&folder);
                eitri::fs::create_dir_all(b, root.join(&rel)).unwrap();
                eitri::replace_file(b, &root.join(&rel).join(file.0), file.1.as_bytes()).unwrap();
                r.add(b, item(&id, ItemKind::Artifact), &rel).unwrap();
            };
            art(
                format!("artifact:gate:p:{kf}"),
                format!("p@gate@fetch@{kf}"),
                ("pkg", "gate".into()),
            );
            art(
                format!("artifact:author:p:{kf}"),
                format!("p@author@fetch@{kf}"),
                ("pkg", "author".into()),
            );
            let rec = Recorded {
                id: image_id.clone(),
                source: "built".into(),
                reference: None,
            };
            art(
                format!("artifact:gate:p:{ki}"),
                format!("p@gate@image@{ki}"),
                (RECORD, serde_json::to_string(&rec).unwrap()),
            );
            art(
                format!("artifact:author:p:{kc}"),
                format!("p@author@command@{kc}"),
                ("tool", "x".into()),
            );
            r.add(
                b,
                item(&format!("image:{image_id}"), ItemKind::Image),
                Path::new(""),
            )
            .unwrap();
            // the file as a version 2 runner left it
            let path = root.join(FILE);
            let mut d: serde_json::Value =
                serde_json::from_str(&eitri::read_string(b, &path, eitri::SMALL_FILE).unwrap())
                    .unwrap();
            d["version"] = 2.into();
            eitri::replace_file(b, &path, serde_json::to_vec(&d).unwrap().as_slice()).unwrap();

            for round in 0..2 {
                let r = Register::open(b, root).unwrap();
                let ids: Vec<String> = r.items().into_iter().map(|i| i.id).collect();
                assert_eq!(
                    ids,
                    [
                        format!("artifact:any:p:{kf}"),
                        format!("artifact:author:p:{kc}"),
                        format!("artifact:gate:p:{ki}"),
                    ],
                    "round {round}"
                );
                let (_, rel) = r.get(&format!("artifact:any:p:{kf}")).unwrap();
                assert_eq!(
                    rel,
                    PathBuf::from("artifacts").join(format!("p@any@fetch@{kf}"))
                );
                assert_eq!(
                    eitri::read_string(b, &root.join(&rel).join("pkg"), eitri::SMALL_FILE).unwrap(),
                    "gate",
                    "the gate's build is the one kept"
                );
                for role in ["gate", "author"] {
                    assert!(
                        !eitri::fs::present(
                            b,
                            root.join("artifacts").join(format!("p@{role}@fetch@{kf}"))
                        ),
                        "{role}'s fetch folder stays"
                    );
                }
                assert_eq!(
                    r.image_of(&format!("artifact:gate:p:{ki}")),
                    Some(image_id.clone()),
                    "the image is a part of its artifact"
                );
                assert!(eitri::fs::is_dir(
                    b,
                    root.join("artifacts")
                        .join(format!("p@author@command@{kc}"))
                ));
                let d: serde_json::Value =
                    serde_json::from_str(&eitri::read_string(b, &path, eitri::SMALL_FILE).unwrap())
                        .unwrap();
                assert_eq!(d["version"], VERSION, "round {round}");
            }
        })
        .unwrap();
    }

    /// [D] an output (pool) folder that is gone leaves the register at a reconcile, planned or at rest, and the one that is
    /// there stays; `forget_gone` does the same with no walk, and names what it dropped.
    #[test]
    fn a_gone_pool_folder_leaves_at_a_reconcile_whatever_its_rest_or_plan() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let mut r = Register::open(b, t.path()).unwrap();
            let evict = forseti::disk::plan::Evict {
                id: String::new(),
                step: 2,
                why: forseti::disk::plan::Why::Quota,
                score: None,
                rule: "disk.quota".into(),
            };
            for rel in ["pool/p/a/1", "pool/p/a/2", "pool/p/a/3"] {
                r.add(b, item(rel, ItemKind::Output), Path::new(rel))
                    .unwrap();
            }
            eitri::fs::create_dir_all(b, t.path().join("pool/p/a/3")).unwrap();
            r.transition(
                b,
                "pool/p/a/2",
                Change::State(forseti::disk::state::Event::Plan(evict)),
                1,
            )
            .unwrap();
            r.reconcile(b);
            assert!(r.get("pool/p/a/1").is_none(), "at rest, gone");
            assert!(r.get("pool/p/a/2").is_none(), "planned, gone");
            assert!(r.get("pool/p/a/3").is_some(), "there");
            r.add(
                b,
                item("pool/p/a/4", ItemKind::Output),
                Path::new("pool/p/a/4"),
            )
            .unwrap();
            assert_eq!(r.forget_gone(b), ["pool/p/a/4".to_string()]);
        })
        .unwrap();
    }

    /// [D] a crash mid-write leaves a temporary file beside the register: the register read is the old one, whole; a
    /// register that does not parse is an error, never an empty register.
    #[test]
    fn the_register_survives_a_crash_mid_write() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let mut r = Register::open(b, t.path()).unwrap();
            r.add(
                b,
                item("jobs/a.1", ItemKind::JobFolder),
                Path::new("jobs/a.1"),
            )
            .unwrap();
            r.add(b, item("slot:s1", ItemKind::Slot), Path::new("slots/s1"))
                .unwrap();
            let whole = eitri::read_string(
                b,
                std::path::Path::new(&t.path().join(FILE)),
                eitri::SMALL_FILE,
            )
            .unwrap();
            // the half-written next version, as a crash between the write and the rename leaves it
            let half = &whole[..whole.len() / 2];
            eitri::replace_file(
                b,
                std::path::Path::new(&t.path().join(format!(".{FILE}.tmp"))),
                AsRef::<[u8]>::as_ref(&half),
            )
            .unwrap();
            let again = Register::open(b, t.path()).unwrap();
            assert_eq!(again.items(), r.items());
            assert_eq!(again.items().len(), 2);
            // and a torn register itself is refused, not read as empty
            eitri::replace_file(
                b,
                std::path::Path::new(&t.path().join(FILE)),
                AsRef::<[u8]>::as_ref(&half),
            )
            .unwrap();
            assert!(Register::open(b, t.path()).is_err());
        })
        .unwrap();
    }

    /// [D] an item's path is checked: only a plain path under the runner folder; an image has none.
    #[test]
    fn an_item_path_must_stay_under_the_root() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let mut r = Register::open(b, t.path()).unwrap();
            for bad in ["/etc", "../x", "jobs/../../x", ""] {
                assert!(
                    r.add(b, item("x", ItemKind::JobFolder), Path::new(bad))
                        .is_err(),
                    "{bad}"
                );
            }
            assert!(
                r.add(b, item("i", ItemKind::Image), Path::new("images/x"))
                    .is_err()
            );
            r.add(b, item("image:abc", ItemKind::Image), Path::new(""))
                .unwrap();
            r.add(
                b,
                item("jobs/b.1", ItemKind::JobFolder),
                Path::new("jobs/b.1"),
            )
            .unwrap();
            r.touch(b, "jobs/b.1", 500).unwrap();
            assert_eq!(r.get("jobs/b.1").unwrap().0.last_used, 500);
            assert!(r.touch(b, "nope", 1).is_err());
            r.remove(b, "jobs/b.1").unwrap();
            assert!(r.get("jobs/b.1").is_none());
        })
        .unwrap();
    }

    /// [D] a folder where items live that nothing registered is reported `unknown` and kept; a registered item whose
    /// folder is gone leaves the register.
    #[test]
    fn an_unregistered_dir_is_reported_unknown_and_kept() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            for d in [
                "jobs/known.1",
                "jobs/stray.1",
                "slots/s1",
                "slots-git/s1",
                "cache/p/public/gate/cargo",
                "bin/v1",
            ] {
                eitri::fs::create_dir_all(b, root.join(d)).unwrap();
            }
            eitri::fs::symlink(b, t.path(), root.join("jobs/link")).unwrap();
            let mut r = Register::open(b, root).unwrap();
            r.add(
                b,
                item("jobs/known.1", ItemKind::JobFolder),
                Path::new("jobs/known.1"),
            )
            .unwrap();
            r.add(b, item("slot:s1", ItemKind::Slot), Path::new("slots/s1"))
                .unwrap();
            r.add(
                b,
                item("jobs/went.1", ItemKind::JobFolder),
                Path::new("jobs/went.1"),
            )
            .unwrap();
            let unknown = r.reconcile(b);
            assert_eq!(
                unknown,
                [
                    // `bin/` holds the bundles (version items) since register v2: one not registered is unknown
                    PathBuf::from("bin/v1"),
                    PathBuf::from("cache/p/public/gate/cargo")
                ]
            );
            assert!(
                r.get("jobs/went.1").is_none(),
                "its folder is gone: it left the register"
            );
            // a folder under `jobs/` is a job folder, never `unknown`
            let (u, rel) = r.get("jobs/stray.1").unwrap();
            assert_eq!(
                (u.kind, rel),
                (ItemKind::JobFolder, PathBuf::from("jobs/stray.1"))
            );
            assert!(eitri::fs::present(b, root.join("jobs/stray.1")), "kept");
            // a second pass reports the unknown ones again and adds nothing new
            assert_eq!(r.reconcile(b).len(), 2);
            assert_eq!(r.items().len(), 5);
        })
        .unwrap();
    }

    /// [D] (desktop, 2026-12-22: 7 health-check job folders of 12-09 to 12-14 stood as `unknown` items, which no rule
    /// removes) A folder under `jobs/` is a job folder: one that the register holds as `unknown`, or does not hold at all,
    /// becomes a job folder last used at its own time (its mtime), so the guard's keep rule ends it.
    #[test]
    fn an_unknown_folder_under_jobs_becomes_a_job_folder_at_its_own_time() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            let mut r = Register::open(b, root).unwrap();
            let old_at = 1_796_789_794_u64; // 2026-12-09
            for name in ["old.1", "new.1"] {
                let dir = root.join("jobs").join(name);
                eitri::fs::create_dir_all(b, &dir).unwrap();
                eitri::fs::open(b, &dir)
                    .unwrap()
                    .set_times(std::fs::FileTimes::new().set_modified(
                        std::time::UNIX_EPOCH + std::time::Duration::from_secs(old_at),
                    ))
                    .unwrap();
            }
            r.add(
                b,
                DiskItem {
                    last_used: 1_797_000_000,
                    ..item("unknown:jobs/old.1", ItemKind::Unknown)
                },
                Path::new("jobs/old.1"),
            )
            .unwrap();
            let unknown = r.reconcile(b);
            assert!(
                unknown.is_empty(),
                "nothing under jobs/ is unknown: {unknown:?}"
            );
            assert!(
                r.get("unknown:jobs/old.1").is_none(),
                "the unknown item is replaced"
            );
            for name in ["jobs/old.1", "jobs/new.1"] {
                let (it, rel) = r.get(name).expect("a job folder");
                assert_eq!((it.kind, rel), (ItemKind::JobFolder, PathBuf::from(name)));
                assert_eq!(it.last_used, old_at, "{name}: last used at its own time");
            }
            assert_eq!(r.reconcile(b), Vec::<PathBuf>::new());
            assert_eq!(r.items().len(), 2, "a second pass adds nothing");
        })
        .unwrap();
    }

    /// [D] tmpfs root (runner disk spec §6.1): a version 1 register is read forward: every entry `Kept` in budget, one
    /// use as of its last use, no cost; the open writes it at once at the current version.
    #[test]
    fn a_version_1_register_migrates_forward() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let mut old = item("jobs/a.1", ItemKind::JobFolder);
            old.bytes = 4096;
            let v1 = serde_json::json!({
                "version": 1,
                "round": 3,
                "items": [{"item": old, "rel": "jobs/a.1", "measured": 2}],
            });
            eitri::replace_file(
                b,
                &t.path().join(FILE),
                serde_json::to_vec(&v1).unwrap().as_slice(),
            )
            .unwrap();
            let mut r = Register::open(b, t.path()).unwrap();
            assert_eq!(r.items(), [old.clone()]);
            assert_eq!(
                r.state("jobs/a.1"),
                Some(ItemState::Kept {
                    why: forseti::disk::state::KeptWhy::InBudget
                })
            );
            let e = &r.entries()[0];
            assert_eq!((e.uses, e.decayed_at, e.cost_s), (1.0, 100, None));
            r.touch(b, "jobs/a.1", 200).unwrap();
            let text = eitri::read_string(b, &t.path().join(FILE), eitri::SMALL_FILE).unwrap();
            let v: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(v["version"], VERSION);
            assert_eq!(v["round"], 3);
        })
        .unwrap();
    }

    /// [D] (cache design, P6: "last used" had two records, the folder's `meta.json` and the register) A use takes the
    /// register's next number, whatever the time says, and a restart keeps it. A file that an older runner wrote has no
    /// number: the item reads 0 (the oldest), and the next use numbers it again. `register.json` is not under
    /// `urdr::schema`: its own version and `reconcile` cover an older file, so a new field with a default is no step.
    #[test]
    fn a_use_takes_the_registers_next_number_and_an_older_file_reads_zero() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let mut r = Register::open(b, t.path()).unwrap();
            for id in ["jobs/a.1", "jobs/b.1"] {
                r.add(b, item(id, ItemKind::JobFolder), Path::new(id))
                    .unwrap();
            }
            assert_eq!(r.used_seq("jobs/a.1"), 0, "never used");
            // the times say a is newer; the numbers say the order of the uses
            r.touch(b, "jobs/a.1", 900).unwrap();
            r.touch(b, "jobs/b.1", 100).unwrap();
            r.touch(b, "jobs/a.1", 50).unwrap();
            assert_eq!(
                (r.used_seq("jobs/b.1"), r.used_seq("jobs/a.1")),
                (2, 3),
                "one counter, one number for each use"
            );
            let again = Register::open(b, t.path()).unwrap();
            assert_eq!(
                (again.used_seq("jobs/b.1"), again.used_seq("jobs/a.1")),
                (2, 3),
                "a restart keeps the numbers"
            );
            // a file with no numbers at all (an older runner wrote it)
            let text = eitri::read_string(b, &t.path().join(FILE), eitri::SMALL_FILE).unwrap();
            let mut v: serde_json::Value = serde_json::from_str(&text).unwrap();
            v.as_object_mut().unwrap().remove("use_seq");
            for it in v["items"].as_array_mut().unwrap() {
                it.as_object_mut().unwrap().remove("used_seq");
            }
            eitri::replace_file(
                b,
                &t.path().join(FILE),
                serde_json::to_vec(&v).unwrap().as_slice(),
            )
            .unwrap();
            let mut old = Register::open(b, t.path()).unwrap();
            assert_eq!(old.used_seq("jobs/a.1"), 0);
            old.touch(b, "jobs/b.1", 200).unwrap();
            assert_eq!(
                (old.used_seq("jobs/b.1"), old.used_seq("jobs/a.1")),
                (1, 0),
                "the oldest has 0 and the next use is numbered from 1"
            );
        })
        .unwrap();
    }

    /// [D] the source (runner disk spec §6.1, "one writer"): no code of the register but its one `apply` (the inside of
    /// `transition`), its parts and `load` changes `entries`; every other change goes through them. Of these, one raises the
    /// change number of an item, and one more writes a size (2026-12-28).
    #[test]
    fn only_transition_changes_an_entry() {
        let src = include_str!("register.rs");
        let code = src.split("#[cfg(test)]").next().unwrap();
        let lines: Vec<&str> = code.lines().collect();
        let body = |head: &str| -> std::ops::Range<usize> {
            let start = lines
                .iter()
                .position(|l| l.trim_start().starts_with(head))
                .unwrap_or_else(|| panic!("no `{head}` in the register"));
            let end = (start..lines.len())
                .find(|i| lines[*i] == "    }")
                .unwrap_or(lines.len());
            start..end
        };
        let only = |heads: &[&str], writes: &[&str]| {
            let allowed: Vec<_> = heads.iter().map(|h| body(h)).collect();
            let writes = |l: &str| writes.iter().any(|w| l.contains(w));
            let strays: Vec<String> = (1..)
                .zip(&lines)
                .filter(|(n, l)| writes(l) && !allowed.iter().any(|r| r.contains(&(n - 1))))
                .map(|(n, l)| format!("{n}: {}", l.trim()))
                .collect();
            assert!(strays.is_empty(), "outside {heads:?}: {strays:#?}");
        };
        // `step_variants` is `load`'s version step: only `load` calls it; `raise`, `keep` and `gone` are `apply`'s own
        let (raise, keep) = ("fn raise(", "fn keep(");
        only(
            &[
                "fn apply(",
                raise,
                keep,
                "fn gone(",
                "fn load(",
                "fn step_variants(",
            ],
            &[
                "entries.insert(",
                "entries.remove(",
                "entries.get_mut(",
                "entries.entry(",
                "entries.clear(",
                "entries.retain(",
                "entries = ",
                "entries.values_mut(",
                "entries.iter_mut(",
            ],
        );
        only(&[raise], &["e.changed = ", "change_seq += "]);
        only(&[keep], &["e.item.bytes = ", "e.item.shared = "]);
        only(&[raise, keep], &["e.item.sizing = "]);
    }

    /// [D] the 2026-12-17 canary: a register written by an older runner holds a policy that lacks a field the policy has
    /// now. The hub sends its policy again at each link, so that policy is dropped, and the register (the guard's
    /// record of what drgnx made) still opens, with its entries; it must never turn every job away.
    #[test]
    fn a_policy_of_an_older_shape_is_dropped_and_the_register_opens() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (policy, _) = forseti::disk::policy::resolve(
                500 * 1_000_000_000,
                forseti::MachineRole::Dedicated,
                &Default::default(),
                Default::default(),
            );
            {
                let mut r = Register::open(b, t.path()).unwrap();
                r.add(
                    b,
                    item("jobs/a.1", ItemKind::JobFolder),
                    Path::new("jobs/a.1"),
                )
                .unwrap();
                r.set_policy(b, &policy).unwrap();
            }
            let file = t.path().join(FILE);
            let text = eitri::read_string(b, file.as_path(), eitri::SMALL_FILE).unwrap();
            let mut doc: serde_json::Value = serde_json::from_str(&text).unwrap();
            let removed = doc["policy"].as_object_mut().unwrap().remove("stop_floor");
            assert!(removed.is_some(), "the policy has the field to remove");
            eitri::replace_file(b, file.as_path(), doc.to_string().as_bytes()).unwrap();
            let again = Register::open(b, t.path()).unwrap();
            assert_eq!(again.policy(), None);
            assert!(again.entries.contains_key("jobs/a.1"), "the entries stay");
        })
        .unwrap();
    }

    /// [D] (audit A3, the downgrade: `ratatoskr update --back` starts the previous hub, whose runner reads the file that
    /// the new one wrote) A register of a newer build opens: unknown fields are ignored, an entry of a kind this build does
    /// not know is kept as it is and written back, and the newer version number stays. It never turns every job away.
    #[test]
    fn a_register_written_by_a_newer_build_opens_and_keeps_what_it_cannot_read() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            {
                let mut r = Register::open(b, t.path()).unwrap();
                r.add(
                    b,
                    item("jobs/a.1", ItemKind::JobFolder),
                    Path::new("jobs/a.1"),
                )
                .unwrap();
            }
            let file = t.path().join(FILE);
            let text = eitri::read_string(b, file.as_path(), eitri::SMALL_FILE).unwrap();
            let mut doc: serde_json::Value = serde_json::from_str(&text).unwrap();
            doc["version"] = (VERSION + 1).into();
            doc["a_field_of_the_next_build"] = serde_json::json!({"x": 1});
            doc["items"][0]["a_field_too"] = serde_json::json!(true);
            let mut future = doc["items"][0].clone();
            future["item"]["id"] = "jobs/future.1".into();
            future["item"]["kind"] = "a-kind-of-the-next-build".into();
            doc["items"].as_array_mut().unwrap().push(future.clone());
            eitri::replace_file(b, file.as_path(), doc.to_string().as_bytes()).unwrap();

            let mut r = Register::open(b, t.path()).expect("a newer register opens");
            assert!(r.get("jobs/a.1").is_some(), "the entry it knows is read");
            assert!(
                r.get("jobs/future.1").is_none(),
                "the one it does not know is not"
            );
            // a change of this build is written, and what it could not read stays, with the newer version
            r.add(
                b,
                item("jobs/b.1", ItemKind::JobFolder),
                Path::new("jobs/b.1"),
            )
            .unwrap();
            let text = eitri::read_string(b, file.as_path(), eitri::SMALL_FILE).unwrap();
            let back: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(back["version"], VERSION + 1, "the newer version stays");
            assert!(
                back["items"].as_array().unwrap().contains(&future),
                "the entry of the newer build is written back as it was: {text}"
            );
            assert_eq!(back["items"].as_array().unwrap().len(), 3);
        })
        .unwrap();
    }

    /// The fields of `register.json` and of its parts, for each version of the file. A field added to a part without a new
    /// version fails [`the_fields_of_the_register_file_are_the_ones_its_version_names`]: the change is a new version
    /// (add its row, never change an old one), so an older runner can tell what it reads.
    const SHAPES: &[(u32, &[&str])] = &[
        (
            3,
            &[
                "file.items",
                "file.partitions",
                "file.policy",
                "file.round",
                "file.trash_next",
                "file.use_seq",
                "file.version",
                "entry.cost_s",
                "entry.decayed_at",
                "entry.digest",
                "entry.image",
                "entry.item",
                "entry.measured",
                "entry.rel",
                "entry.state",
                "entry.used_seq",
                "entry.uses",
                "item.budget_bytes",
                "item.bytes",
                "item.created",
                "item.family",
                "item.id",
                "item.kind",
                "item.last_used",
                "item.machine",
                "item.name",
                "item.owner",
                "item.shared",
                "item.sizing",
                "item.trust",
                "policy.check",
                "policy.clean_below",
                "policy.clean_to",
                "policy.folder_cap",
                "policy.hash",
                "policy.idle_delay_s",
                "policy.keep_uncollected_s",
                "policy.kinds",
                "policy.max_folders",
                "policy.max_pass_s",
                "policy.max_removals",
                "policy.notices",
                "policy.pace_io_pct",
                "policy.pace_max_s",
                "policy.projects",
                "policy.quota",
                "policy.report_paths",
                "policy.reserve",
                "policy.share_copy_cap",
                "policy.slice_bytes",
                "policy.stop_floor",
                "policy.total",
                "policy.unset_floor",
                "cost.cold",
                "cost.warm",
            ],
        ),
        // 4 (output-folder review, 6.1): an entry of a pool folder carries its record (`folder`, optional)
        (
            4,
            &[
                "file.items",
                "file.partitions",
                "file.policy",
                "file.round",
                "file.trash_next",
                "file.use_seq",
                "file.version",
                "entry.cost_s",
                "entry.decayed_at",
                "entry.digest",
                "entry.folder",
                "entry.image",
                "entry.item",
                "entry.measured",
                "entry.rel",
                "entry.state",
                "entry.used_seq",
                "entry.uses",
                "item.budget_bytes",
                "item.bytes",
                "item.created",
                "item.family",
                "item.id",
                "item.kind",
                "item.last_used",
                "item.machine",
                "item.name",
                "item.owner",
                "item.shared",
                "item.sizing",
                "item.trust",
                "policy.check",
                "policy.clean_below",
                "policy.clean_to",
                "policy.hash",
                "policy.idle_delay_s",
                "policy.keep_uncollected_s",
                "policy.kinds",
                "policy.max_folders",
                "policy.max_pass_s",
                "policy.max_removals",
                "policy.notices",
                "policy.pace_io_pct",
                "policy.pace_max_s",
                "policy.projects",
                "policy.quota",
                "policy.report_paths",
                "policy.reserve",
                "policy.share_copy_cap",
                "policy.slice_bytes",
                "policy.stop_floor",
                "policy.total",
                "policy.unset_floor",
                "cost.cold",
                "cost.warm",
            ],
        ),
        // 5 (the reboot rule, 2026-12-22): the file keeps the machine's boot id of the last restart pass (`boot`)
        (
            5,
            &[
                "file.boot",
                "file.items",
                "file.partitions",
                "file.policy",
                "file.round",
                "file.trash_next",
                "file.use_seq",
                "file.version",
                "entry.cost_s",
                "entry.decayed_at",
                "entry.digest",
                "entry.folder",
                "entry.image",
                "entry.item",
                "entry.measured",
                "entry.rel",
                "entry.state",
                "entry.used_seq",
                "entry.uses",
                "item.budget_bytes",
                "item.bytes",
                "item.created",
                "item.family",
                "item.id",
                "item.kind",
                "item.last_used",
                "item.machine",
                "item.name",
                "item.owner",
                "item.shared",
                "item.sizing",
                "item.trust",
                "policy.check",
                "policy.clean_below",
                "policy.clean_to",
                "policy.hash",
                "policy.idle_delay_s",
                "policy.keep_uncollected_s",
                "policy.kinds",
                "policy.max_folders",
                "policy.max_pass_s",
                "policy.max_removals",
                "policy.notices",
                "policy.pace_io_pct",
                "policy.pace_max_s",
                "policy.projects",
                "policy.quota",
                "policy.report_paths",
                "policy.reserve",
                "policy.share_copy_cap",
                "policy.slice_bytes",
                "policy.stop_floor",
                "policy.total",
                "policy.unset_floor",
                "cost.cold",
                "cost.warm",
            ],
        ),
        // 6 (`disk.first-check`, `disk.measure-budget`, `disk.foreign-budget`, 2026-12-22): the policy carries the
        // free-space timer's three times
        (
            6,
            &[
                "file.boot",
                "file.items",
                "file.partitions",
                "file.policy",
                "file.round",
                "file.trash_next",
                "file.use_seq",
                "file.version",
                "entry.cost_s",
                "entry.decayed_at",
                "entry.digest",
                "entry.folder",
                "entry.image",
                "entry.item",
                "entry.measured",
                "entry.rel",
                "entry.state",
                "entry.used_seq",
                "entry.uses",
                "item.budget_bytes",
                "item.bytes",
                "item.created",
                "item.family",
                "item.id",
                "item.kind",
                "item.last_used",
                "item.machine",
                "item.name",
                "item.owner",
                "item.shared",
                "item.sizing",
                "item.trust",
                "policy.check",
                "policy.clean_below",
                "policy.clean_to",
                "policy.first_check_s",
                "policy.foreign_budget_s",
                "policy.hash",
                "policy.idle_delay_s",
                "policy.keep_uncollected_s",
                "policy.kinds",
                "policy.max_folders",
                "policy.max_pass_s",
                "policy.max_removals",
                "policy.measure_budget_s",
                "policy.notices",
                "policy.pace_io_pct",
                "policy.pace_max_s",
                "policy.projects",
                "policy.quota",
                "policy.report_paths",
                "policy.reserve",
                "policy.share_copy_cap",
                "policy.slice_bytes",
                "policy.stop_floor",
                "policy.total",
                "policy.unset_floor",
                "cost.cold",
                "cost.warm",
            ],
        ),
        // 7 (2026-12-25): the file has the results of the builds (`results`), and nothing of the output
        // pool that they replace (`folder` of an entry, `partitions`, `max_folders` of the policy)
        (
            7,
            &[
                "file.boot",
                "file.items",
                "file.policy",
                "file.results",
                "file.round",
                "file.trash_next",
                "file.use_seq",
                "file.version",
                "entry.cost_s",
                "entry.decayed_at",
                "entry.digest",
                "entry.image",
                "entry.item",
                "entry.measured",
                "entry.rel",
                "entry.state",
                "entry.used_seq",
                "entry.uses",
                "item.budget_bytes",
                "item.bytes",
                "item.created",
                "item.family",
                "item.id",
                "item.kind",
                "item.last_used",
                "item.machine",
                "item.name",
                "item.owner",
                "item.shared",
                "item.sizing",
                "item.trust",
                "policy.check",
                "policy.clean_below",
                "policy.clean_to",
                "policy.first_check_s",
                "policy.foreign_budget_s",
                "policy.hash",
                "policy.idle_delay_s",
                "policy.keep_uncollected_s",
                "policy.kinds",
                "policy.max_pass_s",
                "policy.max_removals",
                "policy.measure_budget_s",
                "policy.notices",
                "policy.pace_io_pct",
                "policy.pace_max_s",
                "policy.projects",
                "policy.quota",
                "policy.report_paths",
                "policy.reserve",
                "policy.share_copy_cap",
                "policy.slice_bytes",
                "policy.stop_floor",
                "policy.total",
                "policy.unset_floor",
            ],
        ),
        // 8 (2026-12-28): the policy has the most parts of a result (`stack_max`), the results say which parts were joined
        // (`joined`), and an entry says whether its last read found no size (`unreadable`) and which change of its size was the
        // last (`changed`, a number of `change_seq`)
        (
            8,
            &[
                "file.boot",
                "file.change_seq",
                "file.items",
                "file.policy",
                "file.results",
                "file.round",
                "file.trash_next",
                "file.use_seq",
                "file.version",
                "entry.changed",
                "entry.cost_s",
                "entry.decayed_at",
                "entry.digest",
                "entry.image",
                "entry.item",
                "entry.measured",
                "entry.rel",
                "entry.state",
                "entry.unreadable",
                "entry.used_seq",
                "entry.uses",
                "item.budget_bytes",
                "item.bytes",
                "item.created",
                "item.family",
                "item.id",
                "item.kind",
                "item.last_used",
                "item.machine",
                "item.name",
                "item.owner",
                "item.shared",
                "item.sizing",
                "item.trust",
                "policy.check",
                "policy.clean_below",
                "policy.clean_to",
                "policy.first_check_s",
                "policy.foreign_budget_s",
                "policy.hash",
                "policy.idle_delay_s",
                "policy.keep_uncollected_s",
                "policy.kinds",
                "policy.max_pass_s",
                "policy.max_removals",
                "policy.measure_budget_s",
                "policy.notices",
                "policy.pace_io_pct",
                "policy.pace_max_s",
                "policy.projects",
                "policy.quota",
                "policy.report_paths",
                "policy.reserve",
                "policy.share_copy_cap",
                "policy.slice_bytes",
                "policy.stack_max",
                "policy.stop_floor",
                "policy.total",
                "policy.unset_floor",
            ],
        ),
    ];

    /// The fields of the file's parts that they cannot be read without (the audit's baseline, 2026-12-18): a new field
    /// has a default and never joins this list.
    const REQUIRED: &[&str] = &[
        "file.items",
        "file.version",
        "entry.item",
        "entry.rel",
        "item.bytes",
        "item.created",
        "item.id",
        "item.kind",
        "item.last_used",
        "item.machine",
        "item.owner",
        "item.trust",
        "policy.check",
        "policy.clean_below",
        "policy.clean_to",
        "policy.hash",
        "policy.idle_delay_s",
        "policy.keep_uncollected_s",
        "policy.kinds",
        "policy.max_pass_s",
        "policy.max_removals",
        "policy.pace_io_pct",
        "policy.pace_max_s",
        "policy.projects",
        "policy.reserve",
        "policy.stop_floor",
        "policy.total",
    ];

    /// A register file with one entry of each part: the entry, its item and the policy.
    fn written_register(b: &saman::Blocking, root: &Path) -> serde_json::Value {
        let (policy, _) = forseti::disk::policy::resolve(
            500 * 1_000_000_000,
            forseti::MachineRole::Dedicated,
            &Default::default(),
            Default::default(),
        );
        let mut r = Register::open(b, root).unwrap();
        r.add(
            b,
            item("jobs/a.1", ItemKind::JobFolder),
            Path::new("jobs/a.1"),
        )
        .unwrap();
        r.set_policy(b, &policy).unwrap();
        let text = eitri::read_string(b, root.join(FILE).as_path(), eitri::SMALL_FILE).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    /// [D] (audit A3) The fields of the file, an entry, its item and the policy are the ones that the table
    /// names for `VERSION`.
    #[test]
    fn the_fields_of_the_register_file_are_the_ones_its_version_names() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let doc = written_register(b, t.path());
            let mut got = crate::shape::dotted("file", crate::shape::fields(&doc));
            got.extend(crate::shape::dotted("entry", crate::shape::fields(&doc["items"][0])));
            got.extend(crate::shape::dotted("item", crate::shape::fields(&doc["items"][0]["item"])));
            got.extend(crate::shape::dotted("policy", crate::shape::fields(&doc["policy"])));
            let (_, want) = SHAPES
                .iter()
                .find(|(v, _)| *v == VERSION)
                .unwrap_or_else(|| panic!("no row for version {VERSION}: add one for the new shape"));
            assert_eq!(
                got,
                want.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
                "the shape of register.json changed: a new version number (VERSION) and a new row of SHAPES"
            );
        })
        .unwrap();
    }

    /// [D] (audit A3, C4, C8) The fields that the file's parts cannot be read without are the ones they had when this
    /// test was written; every field added since has a default. A new required field fails here, and a runner of the
    /// next build would refuse the register of this one (2026-12-17).
    #[test]
    fn a_new_field_of_the_register_parts_has_a_default() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let doc = written_register(b, t.path());
            let part = |ty: &str, v: Vec<String>| crate::shape::dotted(ty, v);
            let mut got = part(
                "file",
                crate::shape::required(&serde_json::from_value::<OnDisk>(doc.clone()).unwrap()),
            );
            got.extend(part(
                "entry",
                crate::shape::required(
                    &serde_json::from_value::<Entry>(doc["items"][0].clone()).unwrap(),
                ),
            ));
            got.extend(part(
                "item",
                crate::shape::required(
                    &serde_json::from_value::<DiskItem>(doc["items"][0]["item"].clone()).unwrap(),
                ),
            ));
            got.extend(part(
                "policy",
                crate::shape::required(
                    &serde_json::from_value::<DiskPolicy>(doc["policy"].clone()).unwrap(),
                ),
            ));
            assert_eq!(
                got,
                REQUIRED.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
                "a field added to a part of register.json needs #[serde(default)]"
            );
        })
        .unwrap();
    }

    /// [D] tmpfs root (F7): the policy the hub sent survives a restart of the runner.
    #[test]
    fn the_policy_survives_a_restart() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (policy, _) = forseti::disk::policy::resolve(
                500 * 1_000_000_000,
                forseti::MachineRole::Dedicated,
                &Default::default(),
                Default::default(),
            );
            {
                let mut r = Register::open(b, t.path()).unwrap();
                r.set_policy(b, &policy).unwrap();
            }
            let again = Register::open(b, t.path()).unwrap();
            assert_eq!(again.policy(), Some(policy));
        })
        .unwrap();
    }

    /// [D] tmpfs root (F9): mirrors, runner bundles and telemetry day files are items of their own kinds; a stray
    /// folder under `bin/` or `pool/` is reported `unknown` and kept, and one under `git/` joins as a mirror.
    #[test]
    fn mirrors_bundles_and_telemetry_are_registered() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            for d in [
                "git/repo1",
                "git/stray",
                "bin/v1",
                "bin/v2",
                "pool/q/private/author/tc/out/o9",
                "telemetry",
            ] {
                eitri::fs::create_dir_all(b, root.join(d)).unwrap();
            }
            eitri::replace_file(b, &root.join("telemetry/2026-12-01.bin"), b"x").unwrap();
            let mut r = Register::open(b, root).unwrap();
            crate::sync::mirror::register(b, &mut r, "repo1", 500).unwrap();
            let bundle = |name: &str, at: u64| crate::serve::cleanup::Bundle {
                name: name.into(),
                in_use: false,
                mtime: std::time::UNIX_EPOCH + Duration::from_secs(at),
            };
            crate::serve::cleanup::register_bundles(
                b,
                &mut r,
                &[bundle("v1", 10), bundle("v2", 20)],
            )
            .unwrap();
            let days = crate::serve::telemetry_store::Store::at(&root.join("telemetry"))
                .register_days(b, &mut r)
                .unwrap();
            assert_eq!(days, 1);
            let kind = |id: &str| r.get(id).map(|(i, rel)| (i.kind, rel));
            assert_eq!(
                kind("mirror:repo1"),
                Some((ItemKind::Mirror, PathBuf::from("git/repo1")))
            );
            assert_eq!(
                kind("version:v2"),
                Some((ItemKind::Version, PathBuf::from("bin/v2")))
            );
            assert_eq!(r.get("version:v1").unwrap().0.created, 10);
            assert_eq!(
                kind("telemetry:2026-12-01.bin"),
                Some((
                    ItemKind::Telemetry,
                    PathBuf::from("telemetry/2026-12-01.bin")
                ))
            );
            let unknown = r.reconcile(b);
            assert!(
                !unknown.contains(&PathBuf::from("git/stray")),
                "{unknown:?}"
            );
            assert_eq!(
                r.get("mirror:stray").map(|(i, _)| i.kind),
                Some(ItemKind::Mirror)
            );
            assert!(
                unknown.contains(&PathBuf::from("pool/q/private/author/tc/out/o9")),
                "{unknown:?}"
            );
            assert!(
                !unknown.contains(&PathBuf::from("telemetry/2026-12-01.bin")),
                "{unknown:?}"
            );
            assert!(
                !unknown.contains(&PathBuf::from("git/repo1")),
                "{unknown:?}"
            );
            assert!(!unknown.contains(&PathBuf::from("bin/v1")), "{unknown:?}");
        })
        .unwrap();
    }

    /// A clock that moves 1 s at every reading.
    struct Ticking(AtomicU64);

    impl stund::Provider for Ticking {
        fn sleep(
            &self,
            _d: Duration,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
            Box::pin(std::future::ready(()))
        }
        fn now(&self) -> Duration {
            Duration::from_secs(self.0.fetch_add(1, Ordering::SeqCst))
        }
    }

    /// [D] (Task 9) the slot limit's sizes are the register's: the p95 of what `measure` found for a kind; an item
    /// not sized yet (0 bytes) counts for nothing, and a kind with none sized has 0.
    #[test]
    fn slot_sizes_come_from_the_register() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            let mut r = Register::open(b, root).unwrap();
            assert_eq!(r.p95(ItemKind::Slot), 0);
            for (i, kib) in [64usize, 128, 192, 256].into_iter().enumerate() {
                let rel = format!("slots/s{i}");
                eitri::fs::create_dir_all(b, root.join(&rel)).unwrap();
                eitri::replace_file(
                    b,
                    std::path::Path::new(&root.join(&rel).join("f")),
                    AsRef::<[u8]>::as_ref(&vec![1u8; kib << 10]),
                )
                .unwrap();
                r.add(
                    b,
                    item(&format!("slot:s{i}"), ItemKind::Slot),
                    Path::new(&rel),
                )
                .unwrap();
            }
            assert_eq!(r.p95(ItemKind::Slot), 0, "nothing is sized yet");
            assert_eq!(r.measure(b, Duration::from_secs(3600)), 4);
            let biggest = r.get("slot:s3").unwrap().0.bytes;
            assert!(biggest >= 256 << 10, "{biggest}");
            assert_eq!(
                r.p95(ItemKind::Slot),
                biggest,
                "nearest rank of four is the largest"
            );
            assert_eq!(r.p95(ItemKind::BuildDir), 0, "no build dir is sized");
            // a fifth, never sized, is no zero in the figures
            r.add(b, item("slot:new", ItemKind::Slot), Path::new("slots/new"))
                .unwrap();
            assert_eq!(r.p95(ItemKind::Slot), biggest);
        })
        .unwrap();
    }

    /// [D] sizes are read for the items whose size is not known only: a round stops at its budget and the next reads the
    /// rest, a read round later finds nothing to read; a link is never followed.
    #[test]
    fn measure_sizes_lazily_by_blocks() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            let mut r = Register::open(b, root).unwrap();
            for n in ["a", "b", "c"] {
                let rel = format!("jobs/{n}.1");
                eitri::fs::create_dir_all(b, root.join(&rel)).unwrap();
                eitri::replace_file(
                    b,
                    std::path::Path::new(&root.join(&rel).join("f")),
                    AsRef::<[u8]>::as_ref(&vec![7u8; 64 << 10]),
                )
                .unwrap();
                r.add(b, item(&rel, ItemKind::JobFolder), Path::new(&rel))
                    .unwrap();
            }
            eitri::fs::symlink(b, "/usr", root.join("jobs/a.1/out")).unwrap();
            // each reading moves 1 s: a 2 s budget sizes the first item only (start, then one check passes)
            let _clock = stund::on_this_thread(std::sync::Arc::new(Ticking(AtomicU64::new(0))));
            assert_eq!(r.measure(b, Duration::from_secs(2)), 1);
            assert_eq!(r.measure(b, Duration::from_secs(100)), 2);
            assert_eq!(r.measure(b, Duration::from_secs(100)), 0, "all are read");
            for i in r.items() {
                assert!(
                    i.bytes >= 64 << 10 && i.bytes < 1 << 20,
                    "{}: {}",
                    i.id,
                    i.bytes
                );
                assert!(i.sizing.settled(), "{}: {:?}", i.id, i.sizing);
            }
        })
        .unwrap();
    }

    /// The cost of `measure` on a tree the size of a 100 GB build folder: 100 build dirs of 1000 files each (a cargo
    /// target of 100 GB holds about 100 000 files). The walk's cost is one `lstat` per entry, whatever the bytes, so
    /// the files are small. On the real clock: the hand-over's figure. Run by hand (`--ignored --nocapture`).
    #[test]
    #[ignore = "a timing figure, run by hand"]
    fn measure_cost_on_a_100k_file_tree() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            let mut r = Register::open(b, root).unwrap();
            for d in 0..100 {
                let rel = format!("slots-target/s{d}");
                let dir = root.join(&rel);
                eitri::fs::create_dir_all(b, &dir).unwrap();
                for f in 0..1000 {
                    eitri::replace_file(b, std::path::Path::new(&dir.join(f.to_string())), b"x")
                        .unwrap();
                }
                r.add(
                    b,
                    item(&format!("build:s{d}"), ItemKind::BuildDir),
                    Path::new(&rel),
                )
                .unwrap();
            }
            let start = stund::Instant::now();
            let sized = r.measure(b, Duration::from_secs(3600));
            let took = start.elapsed();
            annall::eline!("measure: {sized} items, 100000 files in {took:?}");
            assert_eq!(sized, 100);
            assert!(took < Duration::from_secs(60), "{took:?}");
        })
        .unwrap();
    }

    /// Makes folder REL under ROOT with N small files and adds it as an item of KIND.
    fn folder(b: &saman::Blocking, r: &mut Register, rel: &str, kind: ItemKind, n: usize) {
        let dir = r.root().join(rel);
        eitri::fs::create_dir_all(b, &dir).unwrap();
        for f in 0..n {
            eitri::replace_file(
                b,
                std::path::Path::new(&dir.join(f.to_string())),
                &[1u8; 4096],
            )
            .unwrap();
        }
        r.add(b, item(rel, kind), Path::new(rel)).unwrap();
    }

    /// [D] (batch 4, F9) a folder added with no bytes is `Measuring`, not a size of 0; a read settles it; a use by a job that
    /// writes in it makes it `Measuring` again until the next read; a read never keeps the size it had (an item that shrank
    /// shrinks).
    #[test]
    fn a_new_folder_is_not_a_size_until_it_is_read_and_a_use_makes_it_unread_again() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let mut r = Register::open(b, t.path()).unwrap();
            folder(b, &mut r, "build/a", ItemKind::BuildDir, 3);
            let it = r.get("build/a").unwrap().0;
            assert_eq!((it.bytes, it.sizing.clone()), (0, Sizing::Measuring));
            assert_eq!(r.measure(b, Duration::from_secs(10)), 1);
            let it = r.get("build/a").unwrap().0;
            assert!(it.sizing.settled() && it.bytes >= 3 * 4096, "{it:?}");
            // a job used it: its size is not known until it is read again
            r.touch(b, "build/a", epoch_s()).unwrap();
            assert_eq!(r.get("build/a").unwrap().0.sizing, Sizing::Measuring);
            // the job removed its files: the next read is what is there now, not the most it ever was
            eitri::fs::remove_dir_all(b, t.path().join("build/a")).unwrap();
            eitri::fs::create_dir_all(b, t.path().join("build/a")).unwrap();
            assert_eq!(r.measure(b, Duration::from_secs(10)), 1);
            let it = r.get("build/a").unwrap().0;
            assert!(it.sizing.settled() && it.bytes < 4096, "{it:?}");
        })
        .unwrap();
    }

    /// [D] (batch 4, change 2) a read that cannot finish ends: it is `Unreadable`, counts the blocks it saw, and is no
    /// longer `Measuring`. Every item leaves `Measuring` within as many rounds as there are items, whatever the budget.
    #[test]
    fn every_item_leaves_measuring_even_when_its_read_reaches_the_bound() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let mut r = Register::open(b, t.path()).unwrap();
            folder(b, &mut r, "outputs/big", ItemKind::Output, 60);
            folder(b, &mut r, "outputs/small", ItemKind::Output, 2);
            // every reading moves 1 s: the 60-file folder takes more than the item bound (30 s)
            let _clock = stund::on_this_thread(std::sync::Arc::new(Ticking(AtomicU64::new(0))));
            // a budget of nothing: each round reads one item (the first always goes)
            let mut rounds = 0;
            while r.items().iter().any(|i| !i.sizing.settled()) {
                assert_eq!(r.measure(b, Duration::ZERO), 1);
                rounds += 1;
                assert!(rounds <= 2, "an item stays Measuring");
            }
            let big = r.get("outputs/big").unwrap().0;
            assert!(
                matches!(big.sizing, Sizing::Unreadable { .. }),
                "{:?}",
                big.sizing
            );
            let small = r.get("outputs/small").unwrap().0;
            assert!(matches!(small.sizing, Sizing::Known { .. }), "{small:?}");
        })
        .unwrap();
    }

    // [D] (review of the flat folder, 2026-12-28) A walk of the extent map that used all its time says nothing of the time for
    // the walk of the blocks: that one counts every file.
    #[test]
    fn the_walk_of_the_blocks_has_its_own_time_after_the_one_of_the_extents() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            for f in 0..10 {
                eitri::replace_file(b, &t.path().join(f.to_string()), &[1u8; 64 << 10]).unwrap();
            }
            // every reading moves 1 s
            let _clock = stund::on_this_thread(std::sync::Arc::new(Ticking(AtomicU64::new(0))));
            let too_long = |out_of_time: &dyn Fn() -> bool| {
                while !out_of_time() {}
                Ok(eitri::Extents {
                    mapped: true,
                    ..Default::default()
                })
            };
            let seen = Some(eitri::FilesSeen::default());
            let size = read_size_by(b, t.path(), ItemKind::Output, seen, &too_long);
            assert!(size.bytes >= 10 * (64 << 10), "{size:?}");
            assert!(matches!(size.sizing, Sizing::Unreadable { .. }), "{size:?}");
        })
        .unwrap();
    }
}
