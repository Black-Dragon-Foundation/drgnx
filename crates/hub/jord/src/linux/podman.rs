//! The one builder of a `podman run` line, shared by the hub's local container jobs and the runners.
//!
//! A request carries an image *name* and a command; everything else is fixed here or comes from the caps: no
//! capabilities, no new privileges, a read-only root with a tmpfs `/tmp`, no network unless one was granted, no swap
//! for a keyed job (any other may swap), the container first in line for the OOM killer and killed whole. The command goes after the image, where
//! podman stops reading options. The image is the allow-list's reference pinned by digest; the caller pulls it, the job
//! never does (`--pull=never`).
//!
//! Locally the worktree is the one mount. On a runner ([`RunnerArgs::runner`]) the container lands in its job's slice
//! (`--cgroup-parent`), carries the runner's label and name prefix, and gets exactly the mount set of [`RunnerMounts`].

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::run::Output;
use crate::ownvar::OwnVar;

/// Why a container job is not run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub message: String,
    /// The job's own spec caused it (a path, a name or a variable its pack gave): the job's fault, never the runner's.
    pub job: bool,
}

impl Refusal {
    /// The error of an attempt that can't start for this refusal: `infra: pack` when the job's spec caused it (no
    /// strike), else the runner's setup.
    pub fn into_error(self) -> villa::Error {
        let e = villa::Error::invalid(self.message);
        if self.job {
            e.with_detail(forseti::classify::infra::PACK)
        } else {
            e
        }
    }
}

/// A refusal the runner's own state or limits caused.
fn refuse(message: impl Into<String>) -> Refusal {
    Refusal {
        message: message.into(),
        job: false,
    }
}

/// A refusal the job's own request caused (what its pack or its spec asked for): `infra: pack`, no strike.
fn refuse_job(message: impl Into<String>) -> Refusal {
    Refusal {
        message: message.into(),
        job: true,
    }
}

/// Where the source (the worktree, a slot, a private copy) appears inside the container.
pub const WORK: &str = "/work";
pub use forseti::outputs::OUTPUTS_INSIDE;

mod conf;
pub mod nested;
mod roviews;
pub mod trace;
pub use conf::{allowed_for, fs_matrix, kvm_projects};
/// Where `drgnx-key` appears.
pub const KEY_HELPER: &str = "/run/drgnx/key";
/// The abstract socket name a keyed job's sidecar listens on for `drgnx-key`, in the namespace the job joins.
pub const KEY_NAME: &str = "drgnx-key";
/// The port the relay sidecar listens on, on the loopback of the namespace it shares with its job.
pub const PROXY_PORT: u16 = 3128;
/// The sidecar's limits (design §5.2): its worst case is about 50 MiB.
const SIDECAR_PIDS: &str = "32";
const SIDECAR_MEMORY: &str = "128m";
/// The user the sidecar runs as (`nobody` in its image).
const SIDECAR_USER: &str = "65534:65534";
/// The least process limit of a container job.
pub const PIDS: u32 = 512;

/// The process limit of a container job whose memory cap is MEM_CAP_MIB: one process per MiB of the cap, at least [`PIDS`].
/// A fixed limit stopped a test run that started a hub in each of 16 threads; the memory cap already bounds what a bomb of
/// processes can hold.
pub fn pids_for(mem_cap_mib: u64) -> u32 {
    u32::try_from(mem_cap_mib).unwrap_or(u32::MAX).max(PIDS)
}
/// The name prefix of the hub's own (local) containers.
pub const LOCAL_PREFIX: &str = "drgnx-job-";
/// A container's OOM score: first in line, before the job's own processes (900) and everything of the user's.
pub const OOM_SCORE: u32 = 1000;

/// One entry of the image allow-list: a name and its reference pinned by digest.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ContainerImage {
    pub name: String,
    pub image: String,
}

/// What the settings fix for every container job.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Caps {
    /// The only images a job may name.
    pub images: Vec<ContainerImage>,
    /// `--memory`, like `4G`; a keyed job's `--memory-swap` is the same (it never swaps), any other job's is unlimited.
    pub memory: String,
    /// `--cpus`, only where a CPU cap is asked for (the bench, a timing island's cores). None: no CPU
    /// quota: a runner's job shares the CPU by `cpu.weight` and its jobserver tokens (the allocator design, 5.3.4).
    #[serde(default)]
    pub cpus: Option<u32>,
    pub pids: u32,
    /// The relay sidecar a job that was granted network, or has keys, shares its network namespace with; none: such
    /// a job is refused.
    pub proxy: Option<JobNet>,
    /// The hosts (`host:port`) a granted network reaches, by tier name.
    pub net_hosts: Vec<(String, Vec<String>)>,
    /// Names the job's proxy resolves to a fixed address instead of asking DNS (a pinned name may lead to a private
    /// address; it must still be in `net_hosts`).  Absent in an older peer's caps: none.
    #[serde(default)]
    pub pins: Vec<(String, std::net::IpAddr)>,
}

/// A granted network is a relay sidecar, not a network: the sidecar runs with `--network=none`, and the job joins its
/// network namespace (`--network=container:`), so the job has a loopback and nothing else, and reaches the owner's
/// proxy through the relay at `127.0.0.1:3128`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct JobNet {
    /// The sidecar's container name ([`net_names`]).
    pub sidecar: String,
}

/// The image a job runs in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageRef {
    /// A name on the allow-list ([`Caps::images`]): the hub's own jobs, and a runner's `job` image.
    Name(String),
    /// `repository@sha256:<digest>`, which the allow-list must hold as it is (a pull by digest, never a tag).
    Digest(String),
    /// An image made for an artifact (an `image` artifact, a toolchain), run by its ID, and only when the label it
    /// carries (`sleipnir`'s `artifact::LABEL`) is the artifact's key. The caller reads the label from the image
    /// (`podman image inspect`); none read counts as a mismatch.
    Id {
        id: String,
        key: forseti::ArtifactKey,
        label: Option<String>,
    },
}

impl From<&str> for ImageRef {
    fn from(name: &str) -> ImageRef {
        ImageRef::Name(name.to_string())
    }
}

/// What a job asks: an image, a command, its source, the network granted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerReq {
    pub image: ImageRef,
    pub argv: Vec<String>,
    /// The source: the session's worktree locally; the slot, or a writer's private copy, on a runner.
    pub worktree: PathBuf,
    /// The folder inside the source the command runs in (relative; empty: the source itself).
    pub subdir: PathBuf,
    /// The job's id (letters and digits); the container is named after it.
    pub job: String,
    /// The matrix granted a network (through the proxy).
    pub net: bool,
    /// A keyed job's `drgnx-key` and keys, here or on a runner; none: a job without keys.
    pub keys: Option<KeyMounts>,
    /// A runner job's mounts besides the source; none: a local job.
    pub runner: Option<RunnerMounts>,
    /// The opt-in features the job needs (`sandbox`, `udmabuf`, `render`, `kvm`), each mapped to its podman argument only
    /// when the runner allows it ([`RunnerArgs::allowed`]); otherwise the job is refused.
    pub features: Vec<Feature>,
}

/// A runner job's mount set, exactly: the source `ro,z` (`rw,Z` for a `writes_tree` copy), the slot's
/// target dir `rw,Z` and one mount per declared cache `rw,z` (and a keyed job's `drgnx-key` `ro,Z`, as anywhere).
/// Nothing else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunnerMounts {
    /// The source is the job's private copy, which it may write.
    pub writes_tree: bool,
    /// The attempt's own writable layer over the read-only source (the runner's own mount, [`own_mounts`]): what the stage
    /// writes in its tree (a lock file, a report, a build folder) lands there and never in the source, another stage
    /// or the cache keys. None: the source is mounted read-only, as it is.
    pub overlay: Option<Overlay>,
    /// The build-output folders the job's stage declares, each `rw,Z` at its own fixed path inside.
    pub outputs: Vec<OutputMount>,
    pub caches: Vec<CacheMount>,
    /// A `git = "ro"` job's read-only git dir, outside the slot: mounted `ro` at [`GIT_DIR_INSIDE`] (the source's `.git`:
    /// no `GIT_*` variable names it); the mirror's objects it borrows are mounted `ro` at `GIT_OBJECTS_INSIDE`.
    pub git_ro: Option<crate::gitro::GitRo>,
    /// The machine's jobserver fifo, for a job that takes part: bind-mounted at [`JOBSERVER_INSIDE`], with `MAKEFLAGS`
    /// naming it.
    pub jobserver: Option<PathBuf>,
    /// A traced job (recorded keys): the shim and the helper's socket are mounted read-only, and the command runs
    /// behind the shim ([`trace`]). None: the job runs as it is.
    pub trace: Option<trace::TraceMounts>,
    /// The artifacts the job uses, each read-only at its own path under [`ART_INSIDE`].
    pub uses: Vec<UseMount>,
    /// An artifact build's `.part` folder: `rw,Z` at [`OUT_INSIDE`].
    pub out: Option<PathBuf>,
    /// The job's own variables (a pack's `env`, the caches' variables), placeholders already expanded. A name of the
    /// builder's own, or one that is not a plain name, is refused. Never a key: keys come through `drgnx-key`.
    pub env: Vec<(String, String)>,
}

pub use crate::linux::overlay::Overlay;

/// The writable layers of REQ that the runner mounts itself before the container starts
/// ([`crate::linux::ownmount`]): the attempt's layer over its source, each output folder's layer and each `cow` use, in
/// the order of their `-v` arguments. Empty: the container needs no mount of the runner's own (`podman run`).
pub fn own_mounts(req: &ContainerReq) -> Vec<crate::linux::ownmount::OwnMount> {
    use crate::linux::ownmount::OwnMount;
    let Some(m) = &req.runner else {
        return vec![];
    };
    let mut out = vec![];
    if let (Some(o), false) = (&m.overlay, m.writes_tree) {
        out.push(OwnMount {
            lowers: vec![req.worktree.clone()],
            upper: Some(o.upper.clone()),
            work: o.work.clone(),
            file: None,
        });
    }
    for o in &m.outputs {
        if let Some(l) = &o.layer {
            out.push(OwnMount {
                lowers: std::iter::once(&o.host).chain(&l.below).cloned().collect(),
                upper: Some(l.upper.clone()),
                work: l.work.clone(),
                file: None,
            });
        }
    }
    for u in &m.uses {
        if let UseMount::Cow {
            host, upper, work, ..
        } = u
        {
            out.push(OwnMount {
                lowers: vec![host.clone()],
                upper: Some(upper.clone()),
                work: work.clone(),
                file: None,
            });
        }
    }
    out
}

/// The `-v` value at DST of the runner's own mount of the layer UPPER and WORK over LOWER: the mount point, bound in
/// plain. No `z`: the mount carries the container's own label (`context=`), and a relabel would write every file of the
/// layer. Each folder is one a mount option carries, or the job is refused here, before any mount.
fn own_volume(lower: &Path, upper: &Path, work: &Path, dst: &str) -> Result<String, Refusal> {
    for p in [lower, upper, work] {
        mount_source(p)?;
    }
    Ok(format!(
        "{}:{dst}:rw",
        mount_source(&crate::linux::ownmount::point(work))?
    ))
}

/// Where a `cow` use of the artifact NAME appears: under the job's tree at AT, else at `/art/NAME`.
fn cow_inside(name: &str, at: Option<&str>) -> Result<String, Refusal> {
    let (base, inside) = match at {
        Some(at) => (WORK, format!("{WORK}/{at}")),
        None => (ART_INSIDE, format!("{ART_INSIDE}/{name}")),
    };
    if !word(name) || !under(base, &inside) {
        return Err(refuse_job(format!(
            "a `cow` use is a plain name or a plain relative `at`: {name:?} {at:?}"
        )));
    }
    Ok(inside)
}

/// One build-output folder of the job: a host folder at its fixed path inside ([`forseti::outputs::inside_of`]). How the
/// tool finds it (an env var or a flag) is the stage's `env` and argv, expanded from `{out:NAME}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputMount {
    pub host: PathBuf,
    pub inside: String,
    /// The folder is the lower layer of the job's own layer (the runner's own mount, [`own_mounts`]): what the job writes lands
    /// in the layer, which the runner merges into the folder or drops at the job's end (`sleipnir`'s `sync::outputs`).
    pub layer: Option<Overlay>,
}

/// The variables the argv builder sets itself: a job's `env` never names one.
const RESERVED_ENV: [&str; 5] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_NO_LAZY_FETCH",
    "MAKEFLAGS",
    DEADLINE_ENV,
];

/// Where a job sees the artifacts it uses (`{art:NAME}` is `/art/NAME`).
pub const ART_INSIDE: &str = "/art";
/// Where an artifact build's `{out}` appears.
pub const OUT_INSIDE: &str = "/out";
/// Where a job's container sees the folder of its cache's stats, an output of the runner's own.
pub const STATS_INSIDE: &str = "/drgnx-stats";
/// Where an author's job sees the gate's partition of a cache, read-only (`{gate:NAME}` is `/cache-gate/NAME`).
pub const GATE_CACHE_INSIDE: &str = "/cache-gate";

/// One use of an artifact: read-only, or `cow`, which never writes the artifact's folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UseMount {
    /// A `command` artifact's committed folder: a read-only bind at `/art/NAME`.
    Dir { host: PathBuf, name: String },
    /// An `image` artifact used `ro`: the image mounted read-only at `/art/NAME` (`--mount type=image`), by ID.
    Image { id: String, name: String },
    /// A `command` or `fetch` artifact used `ro` under the job's tree: a read-only bind at `/work/AT`.
    At {
        host: PathBuf,
        name: String,
        at: String,
    },
    /// A `fetch` or `command` artifact used `cow`: an overlay volume over the committed folder (never written), its
    /// changes in UPPER (with WORK, both folders of the attempt's own), at `/art/NAME`, or `/work/AT` when AT is given.
    Cow {
        host: PathBuf,
        name: String,
        at: Option<String>,
        upper: PathBuf,
        work: PathBuf,
    },
    /// A `cow` use where no overlay mounts: the attempt's own copy of the artifact (HOST, never the artifact's folder),
    /// mounted writable at the same place.
    Copy {
        host: PathBuf,
        name: String,
        at: Option<String>,
    },
}

/// Where a `git = "ro"` job sees its git dir: the source's own `.git`, where git finds it by itself. The job's environment
/// carries no `GIT_DIR` or `GIT_WORK_TREE`: they reach every child, and a test's own `git init` in a temp folder wrote
/// into the job's read-only repository (`cannot copy ... to '/gitdir/description'`, the proof run of 2026-12-13).
pub const GIT_DIR_INSIDE: &str = "/work/.git";

/// Where a job that takes part in the jobserver sees its fifo (`crate::linux::jobserver::INSIDE`).
pub const JOBSERVER_INSIDE: &str = "/jobserver";

/// A cache the job's suite declares: a folder under the runner's `cache/<project>/<trust>/`, at its path inside.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheMount {
    pub host: PathBuf,
    pub inside: String,
    /// An author's job also sees the gate's partition of the cache, read-only, at `/cache-gate/<name>`: its host
    /// folder and the cache's name. A gate's job has none: it sees its own partition only.
    pub gate_ro: Option<(PathBuf, String)>,
}

/// The job's own copy of the `drgnx-key` binary on the host, and the keys it reads: each `(key name, variable)`. The
/// command then runs as `drgnx-key exec NAME=VAR… -- CMD`, so podman's argv and stored config hold the names only,
/// never a value. `drgnx-key` reads them from the job's sidecar (`@drgnx-key` in the namespace the job joins).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyMounts {
    pub helper: PathBuf,
    pub vars: Vec<(String, String)>,
}

/// A key name `drgnx-key` asks for, and a variable a shell can name.
fn key_var_ok(name: &str, var: &str) -> bool {
    let name_ok = !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b));
    let var_ok = var
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && var.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    name_ok && var_ok
}

/// Where the container goes and what it is called: the hub's own jobs, or a runner's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunnerArgs {
    /// `--cgroup-parent`: the job's slice (a runner only; without it podman puts the container under `user.slice`).
    pub cgroup_parent: Option<String>,
    /// `--label drgnx.runner=<hub id>` (a runner only): the runner removes only containers with its label and prefix.
    pub label: Option<String>,
    /// The name is this followed by the job id.
    pub name_prefix: String,
    /// Who owns the containers: the data-dir tag of a hub (8 hex), or `<prefix>/<hub id>` on a runner. A hub's
    /// containers carry it as `drgnx.owner`, and its sidecar's name.
    pub owner: String,
    /// The job container carries the owner's labels (`drgnx.owner` or `drgnx.runner`, and `drgnx.job`), so a sweep
    /// finds exactly its own.
    pub job_labels: bool,
    /// The features this runner allows the job's project (the user's opt-in, per runner and per project).
    pub allowed: Vec<Feature>,
    /// The render node a `render` job gets (`/dev/dri/renderD128`): the one the probe found; none: `render` is refused.
    pub render_node: Option<String>,
    /// The folder of the file-system matrix this runner's config names ([`fs_matrix`]).
    pub fs_matrix: Option<PathBuf>,
    /// The bundle folder the runner's `serve` runs from (`serve::installed_bundle`), for the `installed-bundle`
    /// feature.
    pub installed_bundle: Option<PathBuf>,
    /// A job's `/tmp` on disk (a pack's `tmp = "disk"`): this host folder, mounted `rw,Z` at `/tmp` in place of the
    /// default tmpfs, so a big fixture is no memory and no tmpfs quota ([[fedora45-tmp-usrquota]]). A runner only.
    pub tmp: Option<PathBuf>,
    /// The view of an output-keyed stage's test processes: the wrapper and its table, mounted read-only. A runner only.
    pub view: Option<ViewMounts>,
    /// The attempt's folder for the read-only views of a `nested-containers` job ([`roviews`]); such a job is refused
    /// without it. A runner only.
    pub views: Option<PathBuf>,
    /// What the runner itself sets for the attempt, after the job's own variables: the one way to a `DRGNX_` name of the
    /// runner's. A runner only.
    pub own: Vec<OwnVar>,
}

/// The job's own copy of the `drgnx-view` binary on the host, and the folder of its view table: mounted `ro,Z` at
/// [`VIEW_HELPER`] and [`VIEW_TABLE`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewMounts {
    pub helper: PathBuf,
    pub table: PathBuf,
    /// The attempt's folder of view failures, mounted writable (the wrapper's records are the only thing in it).
    pub failures: PathBuf,
    /// The attempt's folder of the wrapper's seen records, mounted writable.
    pub seen: PathBuf,
}

/// Where `drgnx-view`, its table and its folders of failures and of seen records appear.
pub use crate::viewtable::{
    FAILURES_DIR as VIEW_FAILURES, HELPER as VIEW_HELPER, SEEN_DIR as VIEW_SEEN,
    TABLE_DIR as VIEW_TABLE,
};

/// The variable that holds a job's deadline, in epoch seconds.
pub const DEADLINE_ENV: &str = "DRGNX_JOB_DEADLINE";

impl RunnerArgs {
    /// The hub's own container jobs: `drgnx-job-<id>`, no parent slice, labelled with OWNER_TAG.
    pub fn local(owner_tag: &str) -> RunnerArgs {
        RunnerArgs {
            cgroup_parent: None,
            label: None,
            name_prefix: LOCAL_PREFIX.to_string(),
            owner: owner_tag.to_string(),
            job_labels: true,
            allowed: vec![],
            render_node: None,
            fs_matrix: None,
            installed_bundle: None,
            tmp: None,
            view: None,
            views: None,
            own: vec![],
        }
    }

    /// A runner's: `<prefix>-<id>` in SLICE, labelled with HUB_ID.
    pub fn runner(prefix: &str, hub_id: &str, slice: &str) -> RunnerArgs {
        RunnerArgs {
            cgroup_parent: Some(slice.to_string()),
            label: Some(hub_id.to_string()),
            name_prefix: format!("{prefix}-"),
            owner: format!("{prefix}/{hub_id}"),
            job_labels: true,
            allowed: vec![],
            render_node: None,
            fs_matrix: None,
            installed_bundle: None,
            tmp: None,
            view: None,
            views: None,
            own: vec![],
        }
    }
}

/// A word podman reads as one value: letters, digits, `-`, `_` and `.`, not starting with `-`.
fn plain(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

/// The container name of ID under PREFIX: an id of `[a-z0-9]` (a hub's job), or an attempt's run id `<job>_<n>` (a
/// runner's: each attempt its own container, [`super::slices::run_word`]).
pub fn name_of(prefix: &str, id: &str) -> Result<String, Refusal> {
    if !super::slices::run_word(id) {
        return Err(refuse(
            "a container job's id is letters and digits, or a run id `<job>_<n>`",
        ));
    }
    if !plain(prefix) {
        return Err(refuse(format!(
            "the container prefix {prefix:?} is not a plain name"
        )));
    }
    Ok(format!("{prefix}{id}"))
}

/// The names a networked job's sidecar goes by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetNames {
    /// The sidecar's container name: `drgnx-px-<tag>-<job>` locally, `<prefix>-px-<job>` on a runner.
    pub sidecar: String,
    /// The labels of the sidecar and the job, as `key=value`: `drgnx.owner=<tag>` (a hub) or `drgnx.runner=<hub id>`
    /// (a runner), then `drgnx.job=<job>`.
    pub labels: Vec<String>,
}

/// The sidecar's name and the labels of JOB under RA. A runner whose prefix could make its names those of the hub's
/// (`drgnx-job-…`, `drgnx-px-…`) or of another runner's sidecars (`…-px`) is refused.
pub fn net_names(ra: &RunnerArgs, job: &str) -> Result<NetNames, Refusal> {
    name_of(&ra.name_prefix, job)?;
    let sidecar = match &ra.label {
        None => {
            if !plain(&ra.owner) {
                return Err(refuse(format!(
                    "the owner tag {:?} is not a plain name",
                    ra.owner
                )));
            }
            format!("drgnx-px-{}-{job}", ra.owner)
        }
        Some(_) => {
            let p = &ra.name_prefix;
            if p.starts_with(LOCAL_PREFIX)
                || p.starts_with("drgnx-px-")
                || p.trim_end_matches('-').ends_with("-px")
                || p == "px-"
            {
                return Err(refuse(format!(
                    "the runner prefix {p:?} would give its containers the names of a hub's or another runner's sidecars"
                )));
            }
            format!("{p}px-{job}")
        }
    };
    Ok(NetNames {
        sidecar,
        labels: labels(ra, job)?,
    })
}

/// `drgnx.owner=<tag>` (a hub) or `drgnx.runner=<hub id>` (a runner), then `drgnx.job=<job>`.
fn labels(ra: &RunnerArgs, job: &str) -> Result<Vec<String>, Refusal> {
    let first = match &ra.label {
        Some(hub) => {
            if !plain(hub) {
                return Err(refuse(format!("the hub id {hub:?} is not a plain name")));
            }
            format!("drgnx.runner={hub}")
        }
        None => {
            if !plain(&ra.owner) {
                return Err(refuse(format!(
                    "the owner tag {:?} is not a plain name",
                    ra.owner
                )));
            }
            format!("drgnx.owner={}", ra.owner)
        }
    };
    Ok(vec![first, format!("drgnx.job={job}")])
}

/// `--cgroup-parent=SLICE` of a runner's containers.
fn slice_arg(slice: &str) -> Result<OsString, Refusal> {
    if !plain(slice) || !slice.ends_with(".slice") {
        return Err(refuse(format!(
            "the job's slice {slice:?} is not a slice name"
        )));
    }
    Ok(format!("--cgroup-parent={slice}").into())
}

/// The `podman run` arguments (without the program) for the relay sidecar N names, from IMAGE
/// (`localhost/drgnx-px:<hash>`): attached with `-i` (the channel is its stdin and stdout, never a tty), no network at
/// all, the loopback its job shares, no core dump (`--ulimit core=1`: a piped `core_pattern` honours 1, not 0), and
/// nothing but the relay's flags after the image; KEYS (a keyed job) adds `--keys drgnx-key`, its keys' listener.
pub fn sidecar_argv(
    n: &NetNames,
    ra: &RunnerArgs,
    image: &str,
    keys: bool,
) -> Result<Vec<OsString>, Refusal> {
    if image.is_empty() || image.starts_with('-') || image.contains(char::is_whitespace) {
        return Err(refuse(format!(
            "the sidecar's image {image:?} is not an image name"
        )));
    }
    let mut a: Vec<OsString> = [
        "run",
        "-i",
        "--rm",
        "--pull=never",
        "--log-driver=none",
        "--detach-keys=",
        "--user",
        SIDECAR_USER,
        "--cap-drop=all",
        "--security-opt=no-new-privileges",
        "--read-only",
        "--pids-limit",
        SIDECAR_PIDS,
        "--memory",
        SIDECAR_MEMORY,
        "--memory-swap",
        SIDECAR_MEMORY,
        "--cpus",
        "1",
        "--ulimit",
        "core=1",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    if let Some(slice) = &ra.cgroup_parent {
        a.push(slice_arg(slice)?);
    }
    for l in &n.labels {
        a.push("--label".into());
        a.push(l.into());
    }
    a.extend(["--network=none", "--name"].map(OsString::from));
    a.push((&n.sidecar).into());
    a.push(image.into());
    a.extend(
        [
            "--listen".to_string(),
            format!("127.0.0.1:{PROXY_PORT}"),
            "--job-ip".to_string(),
            "127.0.0.1".to_string(),
        ]
        .map(OsString::from),
    );
    if keys {
        a.extend(["--keys", KEY_NAME].map(OsString::from));
    }
    Ok(a)
}

/// The reference pinned by digest that the allow-list holds for NAME.
pub fn resolve<'a>(caps: &'a Caps, name: &str) -> Result<&'a str, Refusal> {
    let found = caps.images.iter().find(|i| i.name == name).ok_or_else(|| {
        let known: Vec<&str> = caps.images.iter().map(|i| i.name.as_str()).collect();
        refuse(format!(
            "image {name:?} is not on agents-container-images (allowed: {})",
            if known.is_empty() {
                "none".to_string()
            } else {
                known.join(", ")
            }
        ))
    })?;
    if !found.image.contains("@sha256:") || found.image.starts_with('-') {
        return Err(refuse(format!(
            "image {name:?} on agents-container-images is not pinned by digest"
        )));
    }
    Ok(&found.image)
}

/// The image word of the `podman run` line for IMAGE: a name's reference from the allow-list, a digest reference the
/// allow-list holds as it is, or an image ID whose label names its artifact's key.
fn image_arg(caps: &Caps, image: &ImageRef) -> Result<String, Refusal> {
    match image {
        ImageRef::Name(n) => resolve(caps, n).map(str::to_string),
        ImageRef::Digest(d) => {
            let ok = d.contains("@sha256:")
                && !d.starts_with('-')
                && caps.images.iter().any(|i| &i.image == d);
            if ok {
                Ok(d.clone())
            } else {
                Err(refuse(format!(
                    "image {d:?} is not on the project's image allow-list, pinned by digest"
                )))
            }
        }
        ImageRef::Id { id, key, label } => {
            if !image_id_ok(id) {
                return Err(refuse(format!("{id:?} is not an image ID")));
            }
            // the label is the proof the image is this artifact's: an image under another label, or none, never runs
            if label.as_deref() != Some(key.0.as_str()) {
                return Err(refuse(format!(
                    "image {id} does not carry the label of the artifact {} (it has {:?})",
                    key.0, label
                )));
            }
            Ok(id.clone())
        }
    }
}

/// An image ID podman reads as an ID: 12 to 64 lowercase hex digits.
pub fn image_id_ok(id: &str) -> bool {
    (12..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// One plain word for a folder name under `/art` or `/cache-gate`: letters, digits, `-`, `_`, `.`; not empty, not
/// starting with `.` or `-`; no slash, so a name never reaches into a folder of another.
fn word(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with(['.', '-'])
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

/// A path inside the container that is one plain absolute path under PARENT (`/art/NAME`): no `..`, no `:` or `,`.
fn under(parent: &str, inside: &str) -> bool {
    inside
        .strip_prefix(parent)
        .and_then(|r| r.strip_prefix('/'))
        .is_some_and(|r| {
            !r.is_empty()
                && !inside.contains([':', ',', '\n', '\0'])
                && r.split('/').all(|p| !p.is_empty() && p != "." && p != "..")
        })
}

/// A mount source podman reads as one path (a `:` or `,` would add mount options).
fn mount_source(path: &Path) -> Result<String, Refusal> {
    let s = path
        .to_str()
        .filter(|s| path.is_absolute() && !s.contains([':', ',', '\n', '\0']))
        .ok_or_else(|| {
            refuse(format!(
                "a mount must be an absolute path without ':' or ',': {}",
                path.display()
            ))
        })?;
    Ok(s.to_string())
}

/// A size podman reads: digits, then at most one of `K M G T`, not starting with 0.
fn ok_memory(m: &str) -> bool {
    let digits = m.trim_end_matches(['K', 'M', 'G', 'T']);
    !m.is_empty()
        && digits.len() + 1 >= m.len()
        && !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && !m.starts_with('0')
}

/// An opt-in feature of a runner's container (runners design D2): a thing a job may ask for that the user must have
/// allowed, per runner and per project. The names are the placement features.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum Feature {
    /// [`SANDBOX_ARGS`]: bwrap and other namespace sandboxes run inside the job.
    Sandbox,
    /// `--device=/dev/udmabuf`.
    Udmabuf,
    /// `--device=<the render node>`.
    Render,
    /// Network for an artifact build (Task 16): never on a `podman run`.
    BuildNet,
    /// `--device=/dev/kvm`.
    Kvm,
    /// `--cap-add=SYS_PTRACE`: a debugger attaches to the job's own processes (the debug adapters' tests). Like
    /// `sandbox`, only on a `mine` runner where the user enabled it for the project.
    Ptrace,
    /// The machine's file-system matrix (`fs-matrix = "PATH"` under `[features]` of its `runner.conf`): a folder with one
    /// mounted file system per type, bind-mounted read-write at [`FS_MATRIX_INSIDE`] with `DRGNX_TEST_FS_MATRIX` naming
    /// it, for the tests of the pool's file-system rules. A runner without the line does not offer it, so no such job
    /// is placed there.
    FsMatrix,
    /// The bundle folder the runner's `serve` runs from (the installed release's, `<root>/bin/<version>/`),
    /// bind-mounted read-only at [`INSTALLED_BUNDLE_INSIDE`] with `DRGNX_TEST_INSTALLED_BUNDLE` naming it: the install
    /// gate starts the last release's `serve` from it. The runner's own, like the matrix: no project opt-in.
    InstalledBundle,
    /// A job runs its own containers ([`nested`]): id 0 of its own user namespace ([`nested::NESTED_USER`] in place of
    /// `--userns=keep-id`), [`nested::NESTED_ARGS`] and [`SANDBOX_ARGS`]. Only on a `mine` runner that offers it
    /// ([`nested::FACT`]) and where the user enabled it for the project.
    NestedContainers,
    /// `--device=/dev/fuse` and nothing else: a test mounts a file system of its own inside a namespace that the
    /// `sandbox` feature lets it make. Only on a `mine` runner that has the device and where the user enabled it for the
    /// project.
    Fuse,
}

/// Where the file-system matrix is inside a job that asked for it.
pub const FS_MATRIX_INSIDE: &str = "/fs-matrix";

/// Where the runner's installed bundle is inside a job that asked for it.
pub const INSTALLED_BUNDLE_INSIDE: &str = "/installed-bundle";

impl Feature {
    pub fn parse(s: &str) -> Option<Feature> {
        Some(match s {
            "sandbox" => Feature::Sandbox,
            "udmabuf" => Feature::Udmabuf,
            "render" => Feature::Render,
            "build-net" => Feature::BuildNet,
            "kvm" => Feature::Kvm,
            "ptrace" => Feature::Ptrace,
            "fs-matrix" => Feature::FsMatrix,
            "installed-bundle" => Feature::InstalledBundle,
            "nested-containers" => Feature::NestedContainers,
            "fuse" => Feature::Fuse,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Feature::Sandbox => "sandbox",
            Feature::Udmabuf => "udmabuf",
            Feature::Render => "render",
            Feature::BuildNet => "build-net",
            Feature::Kvm => "kvm",
            Feature::Ptrace => "ptrace",
            Feature::FsMatrix => "fs-matrix",
            Feature::InstalledBundle => "installed-bundle",
            Feature::NestedContainers => "nested-containers",
            Feature::Fuse => "fuse",
        }
    }
}

/// What the `sandbox` feature gives the container, so that bwrap and other namespace sandboxes run inside the job:
/// `/proc` and `/sys` unmasked, and no SELinux confinement of the container's process (on a Fedora runner the confined
/// `container_t` may not mount a `devpts` in a new namespace: bwrap's "Can't mount devpts on /dev/pts: Permission
/// denied"). The capabilities stay dropped and `no-new-privileges` stays on. The one owner of these arguments.
pub const SANDBOX_ARGS: [&str; 2] = ["--security-opt=unmask=ALL", "--security-opt=label=disable"];

/// The `podman run` arguments for the features REQ asks for: each only when RA allows it, else a refusal.
fn feature_args(
    req: &ContainerReq,
    ra: &RunnerArgs,
    binds: &mut roviews::Binds,
) -> Result<Vec<OsString>, Refusal> {
    let mut a: Vec<OsString> = vec![];
    for f in &req.features {
        // the matrix and the installed bundle are the runner's own: no per-project opt-in
        let own = (*f == Feature::FsMatrix && ra.fs_matrix.is_some())
            || (*f == Feature::InstalledBundle && ra.installed_bundle.is_some());
        if !own && !ra.allowed.contains(f) {
            let turn_on = match f {
                Feature::Fuse => {
                    " (turn it on: `drgnx runner feature RUNNER fuse on --project PROJECT`)"
                }
                _ => "",
            };
            return Err(refuse_job(format!(
                "this job needs {:?}, which this runner does not allow for its project{turn_on}",
                f.name()
            )));
        }
        a.push(match f {
            Feature::Sandbox => {
                a.extend(SANDBOX_ARGS.iter().map(OsString::from));
                continue;
            }
            // the user swap (`--user=0:0` for keep-id) is in the fixed head ([`argv`]); the rest is here
            Feature::NestedContainers => {
                a.extend(SANDBOX_ARGS.iter().map(OsString::from));
                a.extend(nested::NESTED_ARGS.iter().map(OsString::from));
                continue;
            }
            Feature::Udmabuf => "--device=/dev/udmabuf".into(),
            Feature::Kvm => "--device=/dev/kvm".into(),
            Feature::Fuse => "--device=/dev/fuse".into(),
            Feature::Ptrace => "--cap-add=SYS_PTRACE".into(),
            Feature::FsMatrix => {
                let dir = ra
                    .fs_matrix
                    .as_deref()
                    .ok_or_else(|| refuse("this runner has no file-system matrix to give"))?;
                // `z`: the folder's file systems are the machine's, shared by every job that asks
                a.push("-v".into());
                a.push(format!("{}:{FS_MATRIX_INSIDE}:rw,z", mount_source(dir)?).into());
                a.push("-e".into());
                a.push(format!("DRGNX_TEST_FS_MATRIX={FS_MATRIX_INSIDE}").into());
                continue;
            }
            Feature::InstalledBundle => {
                let dir = ra
                    .installed_bundle
                    .as_deref()
                    .ok_or_else(|| refuse("this runner runs from no bundle folder"))?;
                a.push("-v".into());
                a.push(binds.ro(dir, INSTALLED_BUNDLE_INSIDE, 'z')?);
                a.push("-e".into());
                a.push(format!("DRGNX_TEST_INSTALLED_BUNDLE={INSTALLED_BUNDLE_INSIDE}").into());
                continue;
            }
            Feature::Render => {
                let node = ra
                    .render_node
                    .as_deref()
                    .filter(|n| {
                        n.strip_prefix("/dev/dri/renderD")
                            .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
                    })
                    .ok_or_else(|| refuse("this runner has no render node to give"))?;
                format!("--device={node}").into()
            }
            Feature::BuildNet => {
                return Err(refuse_job(
                    "build-net is for an artifact build, never a container job",
                ));
            }
        });
    }
    Ok(a)
}

/// The `podman run` arguments (without the program) for REQ under CAPS, placed by RA.
pub fn argv(req: &ContainerReq, caps: &Caps, ra: &RunnerArgs) -> Result<Vec<OsString>, Refusal> {
    built(req, caps, ra).map(|(args, _)| args)
}

/// [`argv`], with every mount that the runner makes itself before the container starts: the writable layers
/// ([`own_mounts`]), then the read-only views of a `nested-containers` job. With none the arguments are `podman run`'s,
/// else `podman create`'s.
pub fn built(
    req: &ContainerReq,
    caps: &Caps,
    ra: &RunnerArgs,
) -> Result<(Vec<OsString>, Vec<crate::linux::ownmount::OwnMount>), Refusal> {
    let nested = req.features.contains(&Feature::NestedContainers);
    let mut binds = roviews::Binds::new(match (nested, &ra.views) {
        (false, _) => None,
        (true, Some(dir)) => Some(dir.clone()),
        (true, None) => {
            return Err(refuse(
                "a nested-containers job needs a folder for its read-only views",
            ));
        }
    });
    if req.argv.is_empty() || req.argv[0].is_empty() {
        return Err(refuse_job("a container job needs a command"));
    }
    let image = image_arg(caps, &req.image)?;
    let source = mount_source(&req.worktree)?;
    if !ok_memory(&caps.memory) || caps.cpus == Some(0) || caps.pids == 0 {
        return Err(refuse(
            "agents-job-memory and the CPU and pids limits: a limit that fits podman",
        ));
    }
    // a keyed job reads its keys through its sidecar, networked or not
    let keyed = req.keys.is_some();
    let sidecar = match req.net || keyed {
        false => None,
        true => {
            let p = caps.proxy.as_ref().ok_or_else(|| {
                refuse(if req.net {
                    "this job was granted network access, but it has no proxy to go through"
                } else {
                    "this job has keys, but no sidecar to read them through"
                })
            })?;
            // the sidecar is this job's own: a name from anywhere else is never joined
            if p.sidecar != net_names(ra, &req.job)?.sidecar {
                return Err(refuse(format!(
                    "this job's sidecar {:?} is not the one named for it",
                    p.sidecar
                )));
            }
            Some(p.sidecar.as_str())
        }
    };
    // a container with layers of the runner's own is made first and started after their mounts (`ownmount`): the mounts
    // carry its mount label, which podman picks at the create
    let mut own = own_mounts(req);
    let mut a: Vec<OsString> = [
        "run",
        "--rm",
        "--name",
        &name_of(&ra.name_prefix, &req.job)?,
        "--pull=never",
        // a nested-containers job is id 0 of podman's default rootless map, so id 0 is the runner's user (keep-id maps
        // it to a subuid); the feature's grant is checked in `feature_args`, which refuses the job without it
        if nested {
            nested::NESTED_USER
        } else {
            "--userns=keep-id"
        },
        "--cap-drop=all",
        "--security-opt=no-new-privileges",
        "--read-only",
        // no core dump (a piped `core_pattern` honours 1, not 0) and an init as PID 1, which reaps what its job orphans
        "--ulimit",
        "core=1",
        "--init",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    match &ra.tmp {
        None => {
            a.push("--tmpfs".into());
            a.push("/tmp".into());
        }
        // `tmp = "disk"`: a folder of the job's own, in no memory
        Some(t) => {
            a.push("-v".into());
            a.push(format!("{}:/tmp:rw,Z", mount_source(t)?).into());
        }
    }
    a.push("--pids-limit".into());
    a.push(caps.pids.to_string().into());
    a.push("--memory".into());
    a.push(caps.memory.clone().into());
    // a keyed job never swaps: its keys never reach swap; any other job may swap, so a freeze and `memory.reclaim` free
    // its anonymous memory too (the allocator design 5.3.5; approved by the user 2026-12-21)
    a.push("--memory-swap".into());
    if keyed {
        a.push(caps.memory.clone().into());
    } else {
        a.push("-1".into());
    }
    if let Some(cpus) = caps.cpus {
        a.push("--cpus".into());
        a.push(cpus.to_string().into());
    }
    a.push(format!("--oom-score-adj={OOM_SCORE}").into());
    a.push("--cgroup-conf=memory.oom.group=1".into());
    if let Some(slice) = &ra.cgroup_parent {
        a.push(slice_arg(slice)?);
    }
    if ra.job_labels {
        for l in labels(ra, &req.job)? {
            a.push("--label".into());
            a.push(l.into());
        }
    } else if let Some(hub) = &ra.label {
        if !plain(hub) {
            return Err(refuse(format!("the hub id {hub:?} is not a plain name")));
        }
        a.push("--label".into());
        a.push(format!("drgnx.runner={hub}").into());
    }
    a.extend(feature_args(req, ra, &mut binds)?);
    a.push(
        match sidecar {
            Some(s) => format!("--network=container:{s}"),
            None => "--network=none".to_string(),
        }
        .into(),
    );
    // a job never fetches an object a git dir lacks: no network, and a lazy fetch would only wait
    a.push("-e".into());
    a.push("GIT_NO_LAZY_FETCH=1".into());
    // a job's deadline passes through from the podman client's environment (job-exec's, the hub's job), so a harness
    // can dump its state before its time box ends (design §5.7)
    if ra.job_labels {
        a.push("-e".into());
        a.push(DEADLINE_ENV.into());
    }
    match &req.runner {
        None => {
            a.push("-v".into());
            // the session's worktree: `z`, never `Z`. Two container jobs of one session run at once, and `Z` gives the tree
            // the private label of the one that started last (the first loses every file), after one `setxattr` per file
            a.push(format!("{source}:{WORK}:z").into());
        }
        Some(m) => {
            a.push("-v".into());
            // the slot is shared by the jobs of one slot key: `z` (shared label) and read-only; a private copy is the
            // job's own; an overlay keeps the slot as its read-only lower layer and the attempt's writes in its upper (the
            // runner's own `volatile` mount, `ownmount`)
            a.push(match (&m.overlay, m.writes_tree) {
                (_, true) => format!("{source}:{WORK}:rw,Z").into(),
                (Some(o), false) => own_volume(&req.worktree, &o.upper, &o.work, WORK)?.into(),
                (None, false) => binds.ro(&req.worktree, WORK, 'z')?,
            });
            // the stage's declared outputs, each at its fixed path; how the tool finds one is the stage's own `env`
            // and argv (from its preset), never the builder's
            for o in &m.outputs {
                // the stats command's folder is the runner's own output, mounted after the stage's (`cachestats::attach`)
                let stats = o.inside == STATS_INSIDE;
                if !(stats || under(OUTPUTS_INSIDE, &o.inside) || under(WORK, &o.inside)) {
                    return Err(refuse_job(format!(
                        "an output's path inside the container is not under {OUTPUTS_INSIDE} or {WORK}: {:?}",
                        o.inside
                    )));
                }
                a.push("-v".into());
                a.push(
                    match &o.layer {
                        // the folder and those below it are the lowers of the runner's own mount of the layer
                        Some(l) => {
                            for p in &l.below {
                                mount_source(p)?;
                            }
                            own_volume(&o.host, &l.upper, &l.work, &o.inside)?
                        }
                        None => format!("{}:{}:rw,Z", mount_source(&o.host)?, o.inside),
                    }
                    .into(),
                );
            }
            if let Some(g) = &m.git_ro {
                // the mountpoint `.git` is made in the attempt's own layer: a source mounted read-only has none to make it in
                if m.overlay.is_none() && !m.writes_tree {
                    return Err(refuse_job(
                        "a git = \"ro\" job needs the attempt's own layer over its source, for the `.git` mountpoint",
                    ));
                }
                a.push("-v".into());
                a.push(binds.ro(&g.dir, GIT_DIR_INSIDE, 'z')?);
                // the objects its alternates name: the host path of the mirror is not in the container
                a.push("-v".into());
                a.push(binds.ro(&g.objects, crate::gitro::GIT_OBJECTS_INSIDE, 'z')?);
            }
            if let Some(j) = &m.jobserver {
                a.push("-v".into());
                // `z`: the pool is shared by the jobs that run at once (see the caches below)
                a.push(format!("{}:{JOBSERVER_INSIDE}:rw,z", mount_source(j)?).into());
                a.push("-e".into());
                a.push(format!("MAKEFLAGS=--jobserver-auth=fifo:{JOBSERVER_INSIDE}").into());
            }
            if let Some(t) = &m.trace {
                if req.keys.is_some() || req.net {
                    return Err(refuse_job(
                        "a traced job has no keys and no network (its reads would reach outside the container's files)",
                    ));
                }
                // the container's type is named here, and the helper's socket takes the same one ([`trace::CONTAINER_TYPE`])
                a.push(format!("--security-opt={}", trace::label_arg()).into());
                // read-only: the shim is run, and `connect` on a socket needs no write on its file system
                a.push("-v".into());
                a.push(binds.ro_file(&t.shim, trace::SHIM_INSIDE, 'z')?);
                a.push("-v".into());
                a.push(binds.ro_file(&t.sock, trace::SOCK_INSIDE, 'z')?);
            }
            for c in &m.caches {
                let inside = &c.inside;
                if !inside.starts_with('/')
                    || inside.contains([':', ',', '\n', '\0'])
                    || inside.split('/').any(|p| p == "..")
                    || [
                        WORK,
                        OUTPUTS_INSIDE,
                        "/run/drgnx",
                        "/tmp",
                        ART_INSIDE,
                        OUT_INSIDE,
                        GATE_CACHE_INSIDE,
                    ]
                    .iter()
                    .any(|t| inside == t || inside.starts_with(&format!("{t}/")))
                {
                    return Err(refuse_job(format!(
                        "a cache's path inside the container is not a plain absolute path of its own: {inside:?}"
                    )));
                }
                a.push("-v".into());
                // `z`, never `Z`: the project's jobs that run at once share the folder, and `Z` takes its label from
                // every other running one (they then cannot make a new file in it)
                a.push(format!("{}:{inside}:rw,z", mount_source(&c.host)?).into());
                // an author's job reads the gate's partition, never writes it. A nested-containers job does not get it: a
                // gate's jobs write there while it runs, and the lower folder of a view may not change
                if let (false, Some((gate, name))) = (nested, &c.gate_ro) {
                    let at = format!("{GATE_CACHE_INSIDE}/{name}");
                    if !word(name) || !under(GATE_CACHE_INSIDE, &at) {
                        return Err(refuse_job(format!(
                            "a cache's name is not a plain word: {name:?}"
                        )));
                    }
                    a.push("-v".into());
                    a.push(binds.ro(gate, &at, 'z')?);
                }
            }
            // the artifacts the job uses: read-only, each at its own path
            for u in &m.uses {
                match u {
                    UseMount::Dir { host, name } => {
                        let at = format!("{ART_INSIDE}/{name}");
                        if !word(name) || !under(ART_INSIDE, &at) {
                            return Err(refuse_job(format!(
                                "an artifact's name is not a plain word: {name:?}"
                            )));
                        }
                        a.push("-v".into());
                        a.push(binds.ro(host, &at, 'z')?);
                    }
                    UseMount::Image { id, name } => {
                        let at = format!("{ART_INSIDE}/{name}");
                        if !word(name) || !under(ART_INSIDE, &at) || !image_id_ok(id) {
                            return Err(refuse_job(format!(
                                "an image use is an image ID at a plain name: {id:?} {name:?}"
                            )));
                        }
                        a.push("--mount".into());
                        a.push(format!("type=image,source={id},destination={at},rw=false").into());
                    }
                    // an artifact under the job's tree: read-only
                    UseMount::At { host, name, at } => {
                        let inside = format!("{WORK}/{at}");
                        if !word(name) || !under(WORK, &inside) {
                            return Err(refuse_job(format!(
                                "an artifact's `at` is a plain relative path under the tree: {at:?}"
                            )));
                        }
                        a.push("-v".into());
                        a.push(binds.ro(host, &inside, 'z')?);
                    }
                    // the runner's own mount: the artifact is the lower layer and is never written; the changes are
                    // the attempt's own folders
                    UseMount::Cow {
                        host,
                        name,
                        at,
                        upper,
                        work,
                    } => {
                        let inside = cow_inside(name, at.as_deref())?;
                        a.push("-v".into());
                        a.push(own_volume(host, upper, work, &inside)?.into());
                    }
                    // the attempt's own copy, which no other container mounts: `Z`, as its copy of the tree
                    UseMount::Copy { host, name, at } => {
                        let inside = cow_inside(name, at.as_deref())?;
                        a.push("-v".into());
                        a.push(format!("{}:{inside}:rw,Z", mount_source(host)?).into());
                    }
                }
            }
            if let Some(out) = &m.out {
                a.push("-v".into());
                a.push(format!("{}:{OUT_INSIDE}:rw,Z", mount_source(out)?).into());
            }
            for (k, v) in &m.env {
                let name_ok = k
                    .bytes()
                    .next()
                    .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
                    && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
                if !name_ok
                    || RESERVED_ENV.contains(&k.as_str())
                    || k.starts_with("DRGNX_")
                    || v.contains(['\0', '\n'])
                {
                    return Err(refuse_job(format!(
                        "a job's variable is a plain name of its own, not {k:?}"
                    )));
                }
                a.push("-e".into());
                a.push(format!("{k}={v}").into());
            }
        }
    }
    for v in &ra.own {
        let (name, value) = v.pair();
        a.push("-e".into());
        a.push(format!("{name}={value}").into());
    }
    if let Some(k) = &req.keys {
        a.push("-v".into());
        a.push(binds.ro_file(&k.helper, KEY_HELPER, 'Z')?);
    }
    // the view of the test processes: the wrapper and the table the runner wrote (read-only, as the keys' helper is)
    if let Some(v) = &ra.view {
        a.push("-v".into());
        a.push(binds.ro_file(&v.helper, VIEW_HELPER, 'Z')?);
        a.push("-v".into());
        a.push(binds.ro(&v.table, VIEW_TABLE, 'Z')?);
        a.push("-v".into());
        a.push(format!("{}:{VIEW_FAILURES}:rw,Z", mount_source(&v.failures)?).into());
        a.push("-v".into());
        a.push(format!("{}:{VIEW_SEEN}:rw,Z", mount_source(&v.seen)?).into());
    }
    a.push("-w".into());
    a.push(if req.subdir.as_os_str().is_empty() {
        OsString::from(WORK)
    } else {
        Path::new(WORK).join(&req.subdir).into_os_string()
    });
    if sidecar.is_some() && req.net {
        // the job shares the sidecar's loopback, where the relay listens
        let url = format!("http://127.0.0.1:{PROXY_PORT}");
        for k in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"] {
            a.push("-e".into());
            a.push(format!("{k}={url}").into());
        }
        for k in ["NO_PROXY", "no_proxy"] {
            a.push("-e".into());
            a.push(format!("{k}=localhost,127.0.0.1,::1").into());
        }
    }
    // a keyed job's command runs under drgnx-key, which reads each key from the socket into its own environment and
    // execs the command; the job's request has no field to put anything around it
    let keyed: Vec<OsString> = match &req.keys {
        Some(k) if !k.vars.is_empty() => {
            let mut w: Vec<OsString> = vec![KEY_HELPER.into(), "exec".into()];
            for (name, var) in &k.vars {
                if !key_var_ok(name, var) {
                    return Err(refuse_job(format!(
                        "a key's name or variable is not a plain name: {name:?} {var:?}"
                    )));
                }
                w.push(format!("{name}={var}").into());
            }
            w.push("--".into());
            w
        }
        _ => vec![],
    };
    if !keyed.is_empty() {
        a.push("--entrypoint".into());
        a.push(KEY_HELPER.into());
    }
    a.push(image.into());
    // the entrypoint is drgnx-key itself
    a.extend(keyed.into_iter().skip(1));
    match req.runner.as_ref().and_then(|m| m.trace.as_ref()) {
        // the stage's command runs behind the shim, which installs the filter and then becomes it
        Some(t) => a.extend(
            trace::traced_argv(t.nonce, &req.argv)
                .into_iter()
                .map(OsString::from),
        ),
        None => a.extend(req.argv.iter().map(OsString::from)),
    }
    own.append(&mut binds.views);
    if !own.is_empty() {
        a[0] = "create".into();
    }
    Ok((a, own))
}

/// Where an image build sees the runner's package cache (the recipe's scripts read this path).
pub const BUILD_CACHE_INSIDE: &str = "/var/cache/drgnx-build";

/// An `image` artifact's build: `podman build` of CONTAINERFILE in CONTEXT, labelled with the artifact's key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildReq {
    pub key: forseti::ArtifactKey,
    pub containerfile: PathBuf,
    pub context: PathBuf,
    /// The runner's package cache for image builds ([`BUILD_CACHE_INSIDE`] inside the build): the downloads of dnf and
    /// mise, kept between builds. The recipe takes a lock in it (`flock`), so two builds on it wait for each other.
    pub cache: PathBuf,
    /// Where podman writes the built image's ID (`--iidfile`).
    pub iidfile: PathBuf,
    /// The build reaches the network (the Containerfile installs its tools). Only a runner that allows `build-net` for
    /// the project ([`RunnerArgs::allowed`]) builds with it; the others build with `--network=none`.
    pub net: bool,
    /// The proxy a networked build goes through (`HTTP_PROXY` and the like, as build arguments); none: no proxy variable.
    pub proxy: Option<String>,
    /// The image ID of its base input (`--from`): the base made present here; none: the Containerfile's own `FROM`.
    pub from: Option<String>,
}

/// The `podman build` arguments (without the program) for B on RA: `--pull=never` (the base is the runner's own: its
/// base input's `--from` when it has one),
/// `--layers`, the artifact's label, this build's dnf cache, no network unless `build-net` is allowed for the project.
pub fn build_argv(b: &BuildReq, ra: &RunnerArgs) -> Result<Vec<OsString>, Refusal> {
    if !(b.key.0.len() == 64
        && b.key
            .0
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)))
    {
        return Err(refuse(format!(
            "an artifact's key is 64 hex digits, not {:?}",
            b.key.0
        )));
    }
    if b.net && !ra.allowed.contains(&Feature::BuildNet) {
        return Err(refuse(
            "this build needs the network, which this runner does not allow for its project (build-net)",
        ));
    }
    let mut a: Vec<OsString> = ["build", "--pull=never", "--layers", "--label"]
        .iter()
        .map(OsString::from)
        .collect();
    a.push(format!("org.drgnx.artifact={}", b.key.0).into());
    if let Some(id) = &b.from {
        if !(12..=64).contains(&id.len()) || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(refuse(format!("a base is an image ID, not {id:?}")));
        }
        a.push(format!("--from={id}").into());
    }
    if !b.net {
        a.push("--network=none".into());
    }
    if let Some(p) = &b.proxy
        && b.net
    {
        if p.starts_with('-') || p.contains(['\n', '\0', ' ']) {
            return Err(refuse(format!("a proxy URL is one plain word: {p:?}")));
        }
        for k in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"] {
            a.push("--build-arg".into());
            a.push(format!("{k}={p}").into());
        }
    }
    a.push("--volume".into());
    // `z`, never `Z`: builds of one project, trust and role that run at once share the folder, and `Z` takes its label from
    // every other running one (the flock of the recipe comes after the relabel, so it can not keep them apart)
    a.push(format!("{}:{BUILD_CACHE_INSIDE}:z", mount_source(&b.cache)?).into());
    a.push("--iidfile".into());
    a.push(mount_source(&b.iidfile)?.into());
    a.push("-f".into());
    a.push(mount_source(&b.containerfile)?.into());
    a.push(mount_source(&b.context)?.into());
    Ok(a)
}

/// The `podman pull` arguments for REFERENCE, which is `repository@sha256:<64 hex>`: a pull is by digest only (the
/// project's allow-list is `sync::guard::check_pull`'s business).
pub fn pull_argv(reference: &str) -> Result<Vec<OsString>, Refusal> {
    let ok = reference.split_once("@sha256:").is_some_and(|(repo, d)| {
        !repo.is_empty()
            && !repo.starts_with('-')
            && !repo.contains([' ', '\n', '\0'])
            && d.len() == 64
            && d.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    });
    if !ok {
        return Err(refuse(format!(
            "an image is pulled by digest only (repository@sha256:<64 hex>), not {reference:?}"
        )));
    }
    Ok(["pull", "-q", reference]
        .iter()
        .map(OsString::from)
        .collect())
}

/// Runs `podman ARGS` with exactly ENV; kills it and says so when it makes no progress for LIMIT.
#[track_caller]
pub fn run_limited(
    b: &saman::Blocking,
    podman: &Path,
    args: &[&str],
    env: &[(OsString, OsString)],
    limit: Duration,
) -> villa::Result<Output> {
    let spec = draugr::Spec {
        program: podman.to_path_buf(),
        args: args.iter().map(OsString::from).collect(),
        env: env.to_vec(),
        cwd: None,
        stdin_null: true,
        pass_fds: vec![],
        new_session: false,
    };
    // LIMIT is how long podman may make no progress (no CPU, no bytes read or written), not how long it may take
    match draugr::run::run_supervised(b, spec, limit) {
        Ok(o) => Ok(o),
        Err(e) if e.kind() == std::io::ErrorKind::TimedOut => Err(villa::Error::timeout(format!(
            "podman {} made no progress for {}s; the job is refused",
            args.first().copied().unwrap_or(""),
            limit.as_secs()
        ))
        .with_source(e)),
        Err(e) => Err(villa::Error::io(format!("podman: {e}")).with_source(e)),
    }
}

/// The cgroup controllers a job's caps use: `--memory`, `--pids-limit`, `--cpus`.
pub const CONTROLLERS: [&str; 3] = ["memory", "pids", "cpu"];

/// Whether the podman that `podman info --format json` described (INFO) enforces a job's caps; the reason when it
/// does not. Rootless podman applies limits only on cgroup v2 through the systemd cgroup manager, with the controllers
/// delegated to the user. Without a systemd user session it falls back to `cgroupfs`, where a rootless container may
/// get no cgroup of its own and its limits are dropped with no more than a warning.
pub fn limits_enforced(info: &serde_json::Value) -> villa::Result<()> {
    let host = &info["host"];
    let version = host["cgroupVersion"].as_str().unwrap_or("unknown");
    let manager = host["cgroupManager"].as_str().unwrap_or("unknown");
    if version != "v2" {
        return Err(villa::Error::unavailable(format!(
            "podman runs on cgroup {version}, and the caps need cgroup v2"
        )));
    }
    if manager != "systemd" {
        return Err(villa::Error::unavailable(format!(
            "podman's cgroup manager is {manager}, which cannot enforce a rootless container's caps: \
             it needs a systemd user session (log in, or `loginctl enable-linger`) and the hub its \
             XDG_RUNTIME_DIR or DBUS_SESSION_BUS_ADDRESS"
        )));
    }
    let have: Vec<&str> = host["cgroupControllers"]
        .as_array()
        .map(|a| a.iter().filter_map(|c| c.as_str()).collect())
        .unwrap_or_default();
    let missing: Vec<&str> = CONTROLLERS
        .iter()
        .copied()
        .filter(|c| !have.contains(c))
        .collect();
    if !missing.is_empty() {
        return Err(villa::Error::unavailable(format!(
            "the cgroup controllers {} are not delegated to this user, so podman cannot enforce the caps",
            missing.join(", ")
        )));
    }
    Ok(())
}

/// The reason container jobs are refused here unless PODMAN (run with ENV) enforces their caps
/// ([`limits_enforced`]), asked within LIMIT. Answers the parsed `podman info`, which a networked job's checks read
/// too ([`super::netcheck::net_ready`]).
pub fn check_limits(
    b: &saman::Blocking,
    podman: &Path,
    env: &[(OsString, OsString)],
    limit: Duration,
) -> villa::Result<serde_json::Value> {
    let refused =
        |m: String| villa::Error::unavailable(format!("container jobs are refused here: {m}"));
    let out = run_limited(b, podman, &["info", "--format", "json"], env, limit)?;
    if !out.status.success() {
        return Err(refused(format!(
            "podman info failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let info: serde_json::Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| refused(format!("podman info is not JSON: {e}")))?;
    limits_enforced(&info).map_err(|e| refused(e.message().to_string()))?;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    mod argv;
    use argv::{TAG, caps, on_runner, rcaps, req, strs, with_runner};
    mod fs_layers;
    mod rk;
    mod roviews;
    mod run_limit;
    mod store_mounts;
}
