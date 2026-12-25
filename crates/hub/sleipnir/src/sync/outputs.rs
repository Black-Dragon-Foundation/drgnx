//! The declared build outputs of a job: which are kept as results of builds ([`super::results`]), under which key, and how
//! the job's container sees them (docs/develop/sleipnir.md, "The results of builds").
//!
//! A stage's preset declares build outputs ([`forseti::OutputDecl`]). A [`PoolSlot`] is what must be equal before one job
//! may read what another built: project, trust, role, toolchain, lock files and output. The attempt's fact of what each
//! output started from is its [`Lend`].

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use eitri::LockFile;
use forseti::disk::{DiskItem, ItemKind};
use forseti::{JobTrust, OutputDecl, Role};
use rustix::fs::{FlockOperation, flock};
use serde::{Deserialize, Serialize};

use super::cache::component;
use super::register::Register;
use super::slot::trust_word;

/// A pin of the hub's that names a toolchain (`toolchain:sha256:<hex>`, the identity in a job's [`PoolSlot`]: an image
/// artifact's key, or a pulled image's platform digest). It holds no item: it says which results a job that runs or waits
/// may start from ([`super::results::worth`]).
pub const TOOLCHAIN_PIN: &str = "toolchain:";

/// The file in an attempt's folder that names the lock files its job-exec holds (one path a line).
pub const POOL_HOLD: &str = "pool-hold";

fn io_err(what: &str, e: impl Into<io::Error>) -> villa::Error {
    let e = e.into();
    villa::Error::io(format!("the outputs: {what}: {e}")).with_source(e)
}

/// What must be equal before one job may read what another built.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolSlot {
    pub project: String,
    pub trust: JobTrust,
    pub role: Role,
    pub toolchain: String,
    pub output: String,
    pub lock: Option<String>,
}

impl PoolSlot {
    /// The partition in words: `<project>/<trust>/<role>/<toolchain>[~<lock hash>]/<output>`.
    pub fn partition(&self) -> String {
        let toolchain = match &self.lock {
            Some(l) => format!("{}~{}", component(&self.toolchain), component(l)),
            None => component(&self.toolchain),
        };
        [
            component(&self.project).as_str(),
            trust_word(self.trust),
            self.role.name(),
            &toolchain,
            &component(&self.output),
        ]
        .join("/")
    }
}

/// An output of an attempt, as the container's mount reads it: the output's name, and the folder that the job works in or,
/// with a layer, the lowest one that it sees under the layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pooled {
    pub name: String,
    pub path: PathBuf,
    pub layer: Option<Layer>,
}

/// A job's own layer over the parts of a result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layer {
    /// What the job writes: the upper layer.
    pub upper: PathBuf,
    /// The kernel's work folder of the mount.
    pub work: PathBuf,
    /// The folders under [`Pooled::path`], the top one first: the other parts of the result ([`crate::sync::results`]).
    pub below: Vec<PathBuf>,
}

impl Pooled {
    /// The output NAME of a job that starts from a result, as START shows it: its own part over the parts of the result, or
    /// its own part alone.
    pub fn of_start(start: &crate::sync::results::Start) -> Pooled {
        let name = start.output.clone();
        let Some(m) = start.mount() else {
            return Pooled {
                name,
                path: start.files(),
                layer: None,
            };
        };
        let mut lowers = m.lowers.into_iter();
        Pooled {
            name,
            path: lowers.next().unwrap_or_else(|| start.files()),
            layer: Some(Layer {
                upper: start.files(),
                work: m.work,
                below: lowers.collect(),
            }),
        }
    }
}

impl Layer {
    /// A layer at DIR that is not made (a test of a mount spec).
    #[cfg(test)]
    pub fn at_for_test(dir: &str) -> Layer {
        Layer {
            upper: Path::new(dir).join("upper"),
            work: Path::new(dir).join("work"),
            below: vec![],
        }
    }
}

/// The folders under DIR, by name.
fn subdirs(b: &saman::Blocking, dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = eitri::fs::read_dir(b, dir) else {
        return vec![];
    };
    let mut v: Vec<PathBuf> = rd
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect();
    v.sort();
    v
}

/// Every file and folder under DIR made writable by its owner (read and search too, for a folder), never following a
/// link. A tool that copies a read-only input (a vendored crate's file) keeps its mode, and the container has no right to
/// write over a file whose write bit it lacks, so the next job over this folder would end "Permission denied". One that
/// this user can't change is left as it is, and so is what is no file and no folder (an overlay's record of a removal).
pub(in crate::sync) fn make_writable(b: &saman::Blocking, dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(rd) = eitri::fs::read_dir(b, dir) else {
        return;
    };
    for e in rd.flatten() {
        let path = e.path();
        let Ok(m) = eitri::fs::symlink_metadata(b, &path) else {
            continue;
        };
        if !m.is_dir() && !m.is_file() {
            continue;
        }
        let want = if m.is_dir() { 0o700 } else { 0o200 };
        let mode = m.permissions().mode();
        if mode & want != want
            && eitri::fs::set_permissions(b, &path, fs::Permissions::from_mode(mode | want))
                .is_err()
        {
            continue;
        }
        if m.is_dir() {
            make_writable(b, &path);
        }
    }
}

/// The entries under DIR that a prune takes: those whose name carries a unit key (KEY, or a bare 16-hex folder name of
/// cargo's per-unit layout, `build/<package>/<hash>/`) that USED does not name. A folder with no key of its own is searched
/// down to two levels (the package folders of that layout). SEEN counts the entries that carried a unit key, used or not:
/// zero in a folder that has files means the rule does not fit the tool's layout.
pub(in crate::sync) fn unused_units(
    b: &saman::Blocking,
    dir: &Path,
    (key, used): (&regex::Regex, &BTreeSet<&str>),
    depth: u8,
    seen: &mut usize,
) -> Vec<PathBuf> {
    let mut out = vec![];
    let Ok(rd) = eitri::fs::read_dir(b, dir) else {
        return out;
    };
    for e in rd.flatten() {
        let name = e.file_name();
        let name = name.to_str().unwrap_or_default();
        let bare = name.len() == 16 && name.bytes().all(|c| c.is_ascii_hexdigit());
        let unit = if bare {
            Some(format!("-{name}"))
        } else {
            key.find_iter(name).last().map(|m| m.as_str().to_string())
        };
        match unit {
            Some(u) => {
                *seen += 1;
                if !used.contains(u.as_str()) {
                    out.push(e.path());
                }
            }
            None if depth > 0 && e.file_type().is_ok_and(|t| t.is_dir()) => {
                out.extend(unused_units(b, &e.path(), (key, used), depth - 1, seen));
            }
            None => {}
        }
    }
    out
}

/// The overlay option of a read-only stack of LOWERS (top first, each a path relative to the folder the mount runs in):
/// one `lowerdir+` for each lower, so the list has no length limit and each value stays short (the kernel's fd-based mount
/// API takes an option value of at most 256 bytes; one `lowerdir=` list of absolute paths passed it at 2 lowers). The share
/// probe finds with it how many parts stack ([`crate::sync::share::stack_probe_options`]).
pub fn stack_option(lowers: &[&str]) -> String {
    let mut words: Vec<String> = lowers.iter().map(|l| format!("lowerdir+={l}")).collect();
    words.push("userxattr".into());
    words.join(",")
}

/// Whether the outputs of a job of TRUST with DERIVED fields are kept as results of builds: it declares some, did not opt out
/// (`outputs-pool = false`), is not a `private+keys` job (its outputs are always fresh,
/// [`super::cache::mounts_for`]) and has no network (an entry with `hosts` keeps nothing for another job).
pub fn pooled(derived: &forseti::Derived, trust: JobTrust) -> bool {
    not_pooled(derived, trust).is_none()
}

/// Whether the job's source must be a private clone of its slot: an output whose tool trusts mtimes
/// ([`OutputDecl::mtime`]) makes each start set the mtimes of the source against the result that it starts from
/// ([`super::mtimes::sync_mtimes`]). The slot is shared by every job of one tree, and two results disagree about a file
/// (equal in the one's record, other in the other's), so one source cannot have both times: the job whose sync ran first was given the other's, and its tool took
/// another tree's output for current (F15, 2026-12-17). Each such job has its own source, so its times are its own.
pub fn needs_own_source(derived: &forseti::Derived, trust: JobTrust) -> bool {
    pooled(derived, trust) && derived.outputs.iter().any(|d| d.mtime)
}

/// Why an attempt's outputs are not kept as results of builds (none: they are).
pub fn not_pooled(derived: &forseti::Derived, trust: JobTrust) -> Option<NotPooled> {
    if derived.outputs.is_empty() {
        Some(NotPooled::NoOutputs)
    } else if derived.unpooled {
        Some(NotPooled::OptedOut)
    } else if !derived.hosts.is_empty() {
        Some(NotPooled::Network)
    } else if trust == JobTrust::PrivateKeys {
        Some(NotPooled::Keys)
    } else {
        None
    }
}

/// Why an attempt's outputs are not kept as results of builds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NotPooled {
    NoOutputs,
    /// The stage says `outputs-pool = false`.
    OptedOut,
    /// A job with a network keeps nothing for another job.
    Network,
    /// A `private+keys` job's outputs are always fresh.
    Keys,
}

/// Why an attempt builds in folders of its own although its outputs could be kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Private {
    /// The old output pool could not be opened (the record of an earlier version).
    PoolOpen,
    /// Its start failed on a file.
    Io,
}

/// Which rule of the old output pool chose a folder (in the record of an earlier version).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Pick {
    /// A folder that the same stage built in before.
    Stage,
    /// A folder that no stage claimed.
    Free,
    /// A new folder of the stage.
    New,
}

/// One folder that the old output pool lent an attempt (in the record of an earlier version).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LentFolder {
    pub output: String,
    /// The folder, `o1`.
    pub folder: String,
    /// It held earlier work (warm) or was new or empty (cold).
    pub warm: bool,
    /// Which rule chose it.
    pub pick: Pick,
    /// A new folder started as a copy of this one (`o3`); none: it started empty, or it is not new.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seeded_from: Option<String>,
    /// The job ran in its own layer over this folder (`o3`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layered_over: Option<String>,
    /// How many files of the job's tree differ from what the build it started from was built from; none: a cold start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distance: Option<usize>,
    /// The bytes the removal of unused units freed in it; none: none went.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pruned_bytes: Option<u64>,
    /// How its layer ended, `closed` or `discarded`; none: the job ran in no layer of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer_end: Option<String>,
    /// Why its layer was discarded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer_why: Option<String>,
    /// `false`: the job left nothing it built in it; none: it did, or nobody looked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub built: Option<bool>,
}

/// What the runner did for an attempt's outputs: its fact, kept in the attempt's folder (`lend.json`) and returned in its
/// result as `lend`, so that a cold build always has its reason.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "kebab-case")]
pub enum Lend {
    /// The record of an earlier version: folders of the old output pool.
    Lent {
        folders: Vec<LentFolder>,
        /// How long the job waited in the hub's queue for a folder of this runner, seconds; none: it did not.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        waited_s: Option<u64>,
    },
    NotPooled {
        reason: NotPooled,
    },
    Private {
        reason: Private,
    },
    /// The job works on the results of builds: what each output starts from.
    Started {
        outputs: Vec<StartFact>,
    },
}

/// What one output of an attempt started from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartFact {
    pub output: String,
    /// The result; none: it started empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<forseti::results::Name>,
    /// How many files of the job's tree differ from the tree that the result was built from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distance: Option<usize>,
    /// The parts under the job's own.
    pub parts: usize,
}

/// The file in an attempt's folder that holds its [`Lend`].
pub const LEND_FILE: &str = "lend.json";

/// The phase row of the end of a job's outputs, from LAP's start (`outputs-release`).
pub fn release_rows(lap: &stund::Lap) -> Vec<forseti::phase_row::PhaseRow> {
    use forseti::phase_row::{PhaseRow, name};
    vec![PhaseRow {
        phase: name::OUTPUTS_RELEASE.into(),
        start: lap.start_s(),
        secs: lap.secs(),
    }]
}

/// The key of each of SPEC's declared outputs, with its declaration: the one source of the keys that a start uses. The lock files' blob ids come with the job (`derived.lock_blobs`, from the tree the hub froze).
pub fn keys_of(spec: &forseti::JobSpec) -> Vec<(PoolSlot, OutputDecl)> {
    spec.derived
        .outputs
        .iter()
        .map(|d| (key_of(spec, d, &spec.derived.lock_blobs), d.clone()))
        .collect()
}

/// The key of output D of SPEC's job: its project, trust, role, toolchain, and, for an output reused only with the same
/// lock files, the hash of those files' blob ids in TREE ([`lock_hash`]).
pub fn key_of(spec: &forseti::JobSpec, d: &OutputDecl, tree: &[(String, String)]) -> PoolSlot {
    PoolSlot {
        project: spec.project.as_str().to_string(),
        trust: spec.trust,
        role: spec.role,
        toolchain: spec.derived.toolchain.clone().unwrap_or_default(),
        output: d.name.clone(),
        lock: match &d.reuse {
            forseti::Reuse::Always => None,
            forseti::Reuse::Lock(files) => Some(lock_hash(files, tree)),
        },
    }
}

/// The hash of the blob ids of FILES in TREE, in the order of FILES (a file the tree lacks counts as absent): the
/// results of an output tied to its lock files are partitioned by it.
pub fn lock_hash(files: &[String], tree: &[(String, String)]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for f in files {
        let blob = tree.iter().find(|(p, _)| p == f).map_or("-", |(_, b)| b);
        h.update(format!("{f}\0{blob}\n"));
    }
    h.finalize()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Takes the shared lock on every file that DIR's [`POOL_HOLD`] names, for the job-exec that runs the job: the
/// parts stay held for the job's life, whatever happens to `serve`. None named: nothing held.
pub fn hold_for_job(b: &saman::Blocking, dir: &Path) -> villa::Result<Vec<LockFile>> {
    let text = match eitri::read_string(
        b,
        std::path::Path::new(&dir.join(POOL_HOLD)),
        eitri::SMALL_FILE,
    ) {
        Err(eitri::FsError::Io(e)) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        r => r.map_err(|e| io_err(POOL_HOLD, e))?,
    };
    let mut held = vec![];
    for line in text.lines().filter(|l| !l.is_empty()) {
        let f = eitri::open_lock(b, std::path::Path::new(&line), 0o600)
            .map_err(|e| io_err("a folder's lock", e))?;
        flock(&f, FlockOperation::LockShared).map_err(|e| io_err("a folder's lock", e))?;
        held.push(f);
    }
    Ok(held)
}

/// Writes DIR's [`POOL_HOLD`]: the lock files LOCKS, which the job's `job-exec` holds shared for the job's life.
pub fn write_locks(
    b: &saman::Blocking,
    dir: &Path,
    locks: impl Iterator<Item = PathBuf>,
) -> villa::Result<()> {
    let body: String = locks.map(|l| format!("{}\n", l.display())).collect();
    eitri::replace_file(
        b,
        std::path::Path::new(&dir.join(POOL_HOLD)),
        AsRef::<[u8]>::as_ref(&body),
    )
    .map_err(|e| io_err(POOL_HOLD, e))
}

/// Registers every `slots-target/<id>` the register does not know as an idle build dir (last used at the epoch: the
/// guard may take it at once); returns their ids. Build output is a stage's declared outputs now: these are what
/// slots left from before.
pub fn register_legacy_targets(
    b: &saman::Blocking,
    reg: &mut Register,
    now: u64,
) -> villa::Result<Vec<String>> {
    let mut ids = vec![];
    for dir in subdirs(b, &reg.root().join("slots-target")) {
        let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let id = format!("build:{name}");
        if reg.get(&id).is_some() {
            continue;
        }
        reg.add(
            b,
            DiskItem {
                id: id.clone(),
                kind: ItemKind::BuildDir,
                owner: String::new(),
                machine: String::new(),
                bytes: 0,
                last_used: 0,
                created: now,
                name: None,
                budget_bytes: None,
                shared: 0,
                family: None,
                sizing: Default::default(),
                trust: JobTrust::Private,
            },
            &Path::new("slots-target").join(name),
        )?;
        ids.push(id);
    }
    Ok(ids)
}

#[cfg(test)]
mod tests;
