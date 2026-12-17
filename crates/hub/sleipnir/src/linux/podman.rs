//! The one builder of a `podman run` line, shared by the hub's local container jobs and the runners.
//!
//! A request carries an image *name* and a command; everything else is fixed here or comes from the caps: no
//! capabilities, no new privileges, a read-only root with a tmpfs `/tmp`, no network unless one was granted, swap equal
//! to memory, the container first in line for the OOM killer and killed whole. The command goes after the image, where
//! podman stops reading options. The image is the allow-list's reference pinned by digest; the caller pulls it, the job
//! never does (`--pull=never`).
//!
//! Locally the worktree is the one mount. On a runner ([`RunnerArgs::runner`]) the container lands in its job's slice
//! (`--cgroup-parent`), carries the runner's label and name prefix, and gets exactly the mount set of [`RunnerMounts`].

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::run::Output;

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
    /// `--memory`, like `4G`; `--memory-swap` is the same, so a job never swaps.
    pub memory: String,
    pub cpus: u32,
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
    /// carries ([`crate::artifact::LABEL`]) is the artifact's key. The caller reads the label from the image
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
    /// The attempt's own writable layer over the read-only source (podman's overlay volume, `:O`): what the stage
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
    /// The artifacts the job uses, each read-only at its own path under [`ART_INSIDE`].
    pub uses: Vec<UseMount>,
    /// An artifact build's `.part` folder: `rw,Z` at [`OUT_INSIDE`].
    pub out: Option<PathBuf>,
    /// The job's own variables (a pack's `env`, the caches' variables), placeholders already expanded. A name of the
    /// builder's own, or one that is not a plain name, is refused. Never a key: keys come through `drgnx-key`.
    pub env: Vec<(String, String)>,
}

pub use crate::linux::overlay::Overlay;

/// One build-output folder of the job: a host folder at its fixed path inside ([`forseti::outputs::inside_of`]). How the
/// tool finds it (an env var or a flag) is the stage's `env` and argv, expanded from `{out:NAME}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputMount {
    pub host: PathBuf,
    pub inside: String,
    /// The folder is the lower layer of the job's own layer (podman's overlay volume, `:O`): what the job writes lands
    /// in the layer, which the runner merges into the folder or drops at the job's end ([`crate::sync::outputs`]).
    pub layer: Option<crate::sync::outputs::Layer>,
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
/// Where an author's job sees the gate's partition of a cache, read-only (`{gate:NAME}` is `/cache-gate/NAME`).
pub const GATE_CACHE_INSIDE: &str = "/cache-gate";

/// One read-only use of an artifact.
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
    /// A job's `/tmp` on disk (a pack's `tmp = "disk"`): this host folder, mounted `rw,Z` at `/tmp` in place of the
    /// default tmpfs, so a big fixture is no memory and no tmpfs quota ([[fedora45-tmp-usrquota]]). A runner only.
    pub tmp: Option<PathBuf>,
}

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
            tmp: None,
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
            tmp: None,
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

/// The container name of job ID under PREFIX (an id of `[a-z0-9]`, as the runner makes them).
pub fn name_of(prefix: &str, id: &str) -> Result<String, Refusal> {
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(refuse("a container job's id is letters and digits"));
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
}

/// Where the file-system matrix is inside a job that asked for it.
pub const FS_MATRIX_INSIDE: &str = "/fs-matrix";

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
        }
    }
}

/// What the `sandbox` feature gives the container, so that bwrap and other namespace sandboxes run inside the job:
/// `/proc` and `/sys` unmasked, and no SELinux confinement of the container's process (on a Fedora runner the confined
/// `container_t` may not mount a `devpts` in a new namespace: bwrap's "Can't mount devpts on /dev/pts: Permission
/// denied"). The capabilities stay dropped and `no-new-privileges` stays on. The one owner of these arguments.
pub const SANDBOX_ARGS: [&str; 2] = ["--security-opt=unmask=ALL", "--security-opt=label=disable"];

/// The `podman run` arguments for the features REQ asks for: each only when RA allows it, else a refusal.
fn feature_args(req: &ContainerReq, ra: &RunnerArgs) -> Result<Vec<OsString>, Refusal> {
    let mut a: Vec<OsString> = vec![];
    for f in &req.features {
        // the matrix is the runner's own: its config line is the owner's word, no per-project opt-in
        let own = *f == Feature::FsMatrix && ra.fs_matrix.is_some();
        if !own && !ra.allowed.contains(f) {
            return Err(refuse_job(format!(
                "this job needs {:?}, which this runner does not allow for its project",
                f.name()
            )));
        }
        a.push(match f {
            Feature::Sandbox => {
                a.extend(SANDBOX_ARGS.iter().map(OsString::from));
                continue;
            }
            Feature::Udmabuf => "--device=/dev/udmabuf".into(),
            Feature::Kvm => "--device=/dev/kvm".into(),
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
    if req.argv.is_empty() || req.argv[0].is_empty() {
        return Err(refuse_job("a container job needs a command"));
    }
    let image = image_arg(caps, &req.image)?;
    let source = mount_source(&req.worktree)?;
    if !ok_memory(&caps.memory) || caps.cpus == 0 || caps.pids == 0 {
        return Err(refuse(
            "agents-job-memory, agents-job-cpus: a limit that fits podman",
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
    let mut a: Vec<OsString> = [
        "run",
        "--rm",
        "--name",
        &name_of(&ra.name_prefix, &req.job)?,
        "--pull=never",
        "--userns=keep-id",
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
    a.push("--memory-swap".into());
    a.push(caps.memory.clone().into());
    a.push("--cpus".into());
    a.push(caps.cpus.to_string().into());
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
    a.extend(feature_args(req, ra)?);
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
            // job's own; an overlay keeps the slot as its read-only lower layer and the attempt's writes in its upper
            a.push(match (&m.overlay, m.writes_tree) {
                (_, true) => format!("{source}:{WORK}:rw,Z").into(),
                // podman takes no `z` with `O`: the layer's mount carries the container's own label
                (Some(o), false) => format!(
                    "{source}:{WORK}:O,upperdir={},workdir={}",
                    mount_source(&o.upper)?,
                    mount_source(&o.work)?
                )
                .into(),
                (None, false) => format!("{source}:{WORK}:ro,z").into(),
            });
            // the stage's declared outputs, each at its fixed path; how the tool finds one is the stage's own `env`
            // and argv (from its preset), never the builder's
            for o in &m.outputs {
                // the stats command's folder is the runner's own output, mounted after the stage's (`cachestats::attach`)
                let stats = o.inside == super::cachestats::INSIDE;
                if !(stats || under(OUTPUTS_INSIDE, &o.inside) || under(WORK, &o.inside)) {
                    return Err(refuse_job(format!(
                        "an output's path inside the container is not under {OUTPUTS_INSIDE} or {WORK}: {:?}",
                        o.inside
                    )));
                }
                a.push("-v".into());
                a.push(
                    match &o.layer {
                        // podman takes no `z` with `O`: the layer's mount carries the container's own label
                        Some(l) => format!(
                            "{}:{}:O,upperdir={},workdir={}",
                            mount_source(&o.host)?,
                            o.inside,
                            mount_source(&l.upper)?,
                            mount_source(&l.work)?
                        ),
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
                a.push(format!("{}:{GIT_DIR_INSIDE}:ro,z", mount_source(&g.dir)?).into());
                // the objects its alternates name: the host path of the mirror is not in the container
                a.push("-v".into());
                a.push(
                    format!(
                        "{}:{}:ro,z",
                        mount_source(&g.objects)?,
                        crate::gitro::GIT_OBJECTS_INSIDE
                    )
                    .into(),
                );
            }
            if let Some(j) = &m.jobserver {
                a.push("-v".into());
                // `z`: the pool is shared by the jobs that run at once (see the caches below)
                a.push(format!("{}:{JOBSERVER_INSIDE}:rw,z", mount_source(j)?).into());
                a.push("-e".into());
                a.push(format!("MAKEFLAGS=--jobserver-auth=fifo:{JOBSERVER_INSIDE}").into());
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
                // an author's job reads the gate's partition, never writes it
                if let Some((gate, name)) = &c.gate_ro {
                    let at = format!("{GATE_CACHE_INSIDE}/{name}");
                    if !word(name) || !under(GATE_CACHE_INSIDE, &at) {
                        return Err(refuse_job(format!(
                            "a cache's name is not a plain word: {name:?}"
                        )));
                    }
                    a.push("-v".into());
                    a.push(format!("{}:{at}:ro,z", mount_source(gate)?).into());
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
                        a.push(format!("{}:{at}:ro,z", mount_source(host)?).into());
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
                        a.push(format!("{}:{inside}:ro,z", mount_source(host)?).into());
                    }
                    // an overlay volume: the artifact is the lower layer and is never written; the changes are the
                    // attempt's own folders
                    UseMount::Cow {
                        host,
                        name,
                        at,
                        upper,
                        work,
                    } => {
                        let inside = match at {
                            Some(at) => format!("{WORK}/{at}"),
                            None => format!("{ART_INSIDE}/{name}"),
                        };
                        let base = if at.is_some() { WORK } else { ART_INSIDE };
                        if !word(name) || !under(base, &inside) {
                            return Err(refuse_job(format!(
                                "a `cow` use is a plain name or a plain relative `at`: {name:?} {at:?}"
                            )));
                        }
                        a.push("-v".into());
                        a.push(
                            format!(
                                "{}:{inside}:O,upperdir={},workdir={}",
                                mount_source(host)?,
                                mount_source(upper)?,
                                mount_source(work)?
                            )
                            .into(),
                        );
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
    if let Some(k) = &req.keys {
        a.push("-v".into());
        a.push(format!("{}:{KEY_HELPER}:ro,Z", mount_source(&k.helper)?).into());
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
    a.extend(req.argv.iter().map(OsString::from));
    Ok(a)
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

    mod fs_layers;
    mod run_limit;
    mod store_mounts;

    const REF: &str = "registry.example/tools@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    const TAG: &str = "0a1b2c3d";

    fn caps() -> Caps {
        Caps {
            images: vec![ContainerImage {
                name: "tools".into(),
                image: REF.into(),
            }],
            memory: "4G".into(),
            cpus: 2,
            pids: PIDS,
            net_hosts: vec![("packages".into(), vec!["crates.io:443".into()])],
            proxy: Some(JobNet {
                sidecar: "drgnx-px-0a1b2c3d-x1a".into(),
            }),
            pins: vec![],
        }
    }

    /// The caps of a runner job: its sidecar is named by the runner's prefix.
    fn rcaps() -> Caps {
        Caps {
            proxy: Some(JobNet {
                sidecar: "drgnx-run-px-x1a".into(),
            }),
            ..caps()
        }
    }

    fn req(argv: &[&str]) -> ContainerReq {
        ContainerReq {
            features: vec![],
            image: "tools".into(),
            argv: argv.iter().map(|s| s.to_string()).collect(),
            worktree: "/work/tree".into(),
            subdir: PathBuf::new(),
            job: "x1a".into(),
            net: false,
            keys: None,
            runner: None,
        }
    }

    fn runner_req(argv: &[&str]) -> ContainerReq {
        ContainerReq {
            worktree: "/r/slots/k1".into(),
            runner: Some(RunnerMounts {
                writes_tree: false,
                overlay: None,
                outputs: vec![OutputMount {
                    layer: None,
                    host: "/r/slots/k1-target".into(),
                    inside: "/outputs/target".into(),
                }],
                caches: vec![CacheMount {
                    host: "/r/cache/p/public/cargo".into(),
                    inside: "/cache/cargo".into(),
                    gate_ro: None,
                }],
                git_ro: None,
                jobserver: None,
                uses: vec![],
                out: None,
                env: vec![],
            }),
            keys: Some(KeyMounts {
                helper: "/r/bin/0.1.0/drgnx-key".into(),
                vars: vec![],
            }),
            ..req(argv)
        }
    }

    /// [D] A keyed job's command runs as `drgnx-key exec NAME=VAR… -- CMD`: drgnx-key is the entrypoint; the argv holds
    /// the names only, and a name podman or a shell would misread is refused.
    #[test]
    fn a_keyed_job_runs_under_drgnx_key_exec_with_names_only() {
        let mut r = runner_req(&["cargo", "publish"]);
        r.keys.as_mut().unwrap().vars = vec![
            ("CRATES_IO".into(), "CARGO_REGISTRY_TOKEN".into()),
            ("gh-token".into(), "GH_TOKEN".into()),
        ];
        let a = on_runner(&r, &rcaps()).unwrap();
        let image = a.iter().position(|s| s == REF).unwrap();
        assert_eq!(a[image - 2..image], ["--entrypoint", "/run/drgnx/key"]);
        assert_eq!(
            a[image + 1..],
            [
                "exec",
                "CRATES_IO=CARGO_REGISTRY_TOKEN",
                "gh-token=GH_TOKEN",
                "--",
                "cargo",
                "publish"
            ]
        );
        assert!(
            !a.iter()
                .any(|s| s.starts_with("--env") || s.starts_with("--secret"))
        );
        for (name, var) in [
            ("A B", "V"),
            ("A", "1V"),
            ("A=B", "V"),
            ("A", "V-W"),
            ("", "V"),
            ("A", ""),
        ] {
            let mut r = runner_req(&["ls"]);
            r.keys.as_mut().unwrap().vars = vec![(name.into(), var.into())];
            assert!(on_runner(&r, &rcaps()).is_err(), "{name:?} {var:?}");
        }
    }

    /// [D] A keyed job reads its keys through its own sidecar (`@drgnx-key` in the network namespace it joins), with
    /// or without a network grant: it joins the sidecar named for it, gets the proxy variables only when granted a
    /// network, and its argv holds no key socket and no label override. A keyed job with no sidecar, or another
    /// job's, is refused.
    #[test]
    fn a_keyed_job_reads_its_keys_through_its_own_sidecar() {
        let r = runner_req(&["ls"]);
        assert!(!r.net);
        let a = on_runner(&r, &rcaps()).unwrap();
        assert!(a.contains(&"--network=container:drgnx-run-px-x1a".to_string()));
        assert!(!a.iter().any(|s| s.contains("PROXY")), "{a:?}");
        assert!(
            !a.iter()
                .any(|s| s.contains(concat!("key", ".sock")) || s.starts_with("label=")),
            "{a:?}"
        );
        let mut net = runner_req(&["ls"]);
        net.net = true;
        let a = on_runner(&net, &rcaps()).unwrap();
        assert!(a.contains(&"--network=container:drgnx-run-px-x1a".to_string()));
        assert!(a.iter().any(|s| s == "HTTPS_PROXY=http://127.0.0.1:3128"));
        let none = Caps {
            proxy: None,
            ..caps()
        };
        let e = on_runner(&r, &none).unwrap_err();
        assert!(e.message.contains("keys"), "{}", e.message);
        // caps() names the hub's sidecar for x1a, not this runner's
        assert!(on_runner(&r, &caps()).is_err());
        // an unkeyed job without a grant joins nothing
        let mut plain = runner_req(&["ls"]);
        plain.keys = None;
        let a = on_runner(&plain, &rcaps()).unwrap();
        assert!(a.contains(&"--network=none".to_string()));
    }

    /// [D] lint: no container job's keys go through a key socket file (they go over the sidecar's `@drgnx-key`): no
    /// write to the thread's socket-create attribute anywhere, and no key socket file in the sources of the runner, the
    /// hub, the relay or the sandbox but the hub's own key server for command jobs on its machine (`exec/keys.rs` and
    /// its rows), which no container mounts.
    #[test]
    fn no_source_makes_or_mounts_a_key_socket() {
        saman::entry(|b| {
            fn walk(b: &saman::Blocking, d: &Path, out: &mut Vec<PathBuf>) {
                for e in eitri::fs::read_dir(b, d).unwrap().flatten() {
                    let p = e.path();
                    if eitri::fs::is_dir(b, &p) {
                        walk(b, &p, out);
                    } else if p.extension().is_some_and(|x| x == "rs") {
                        out.push(p);
                    }
                }
            }
            let needles = [concat!("sock", "create"), concat!("key", ".sock")];
            let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
            let mut files = vec![];
            for c in ["sleipnir", "ratatoskr", "ferja", "gleipnir"] {
                walk(b, &crates.join(c).join("src"), &mut files);
                walk(b, &crates.join(c).join("tests"), &mut files);
            }
            assert!(files.len() > 20, "the sources: {}", files.len());
            let local_key_server = ["ratatoskr/src/exec/keys.rs", "ratatoskr/src/exec/tests.rs"];
            let mut hits = vec![];
            for f in files {
                let text =
                    eitri::read_string(b, std::path::Path::new(&f), eitri::SMALL_FILE).unwrap();
                let local = local_key_server.iter().any(|s| f.ends_with(s));
                for (i, l) in text.lines().enumerate() {
                    if needles
                        .iter()
                        .any(|n| l.contains(n) && !(local && *n == needles[1]))
                    {
                        hits.push(format!("{}:{}: {}", f.display(), i + 1, l.trim()));
                    }
                }
            }
            assert!(hits.is_empty(), "{hits:#?}");
        })
        .unwrap();
    }

    /// A keyed job of the hub's own runs as a runner's does: its copy of `drgnx-key` mounted read-only as the
    /// entrypoint, the names only in its argv, and its keys read through its own sidecar (the hub's name for it), with
    /// or without a network grant.
    #[test]
    fn a_keyed_job_here_runs_under_drgnx_key_through_its_sidecar() {
        let mut r = req(&["make", "publish"]);
        r.keys = Some(KeyMounts {
            helper: "/d/jobs/x1a/drgnx-key".into(),
            vars: vec![("CRATES_IO".into(), "CRATES_IO".into())],
        });
        let a = local(&r, &caps()).unwrap();
        assert!(a.contains(&"--network=container:drgnx-px-0a1b2c3d-x1a".to_string()));
        assert!(
            a.windows(2)
                .any(|w| w == ["-v", "/d/jobs/x1a/drgnx-key:/run/drgnx/key:ro,Z"])
        );
        assert!(!a.iter().any(|s| s.contains("PROXY")), "{a:?}");
        let image = a.iter().position(|s| s == REF).unwrap();
        assert_eq!(a[image - 2..image], ["--entrypoint", "/run/drgnx/key"]);
        assert_eq!(
            a[image + 1..],
            ["exec", "CRATES_IO=CRATES_IO", "--", "make", "publish"]
        );
        let none = Caps {
            proxy: None,
            ..caps()
        };
        assert!(local(&r, &none).unwrap_err().message.contains("keys"));
        // a runner's sidecar is never joined here
        assert!(local(&r, &rcaps()).is_err());
    }

    /// [D] No job, keyed or not, here or on a runner, carries a label override.
    #[test]
    fn no_job_carries_a_label_override() {
        let mut r = runner_req(&["ls"]);
        r.keys = None;
        for a in [
            on_runner(&runner_req(&["ls"]), &rcaps()).unwrap(),
            on_runner(&r, &caps()).unwrap(),
            local(&req(&["ls"]), &caps()).unwrap(),
        ] {
            assert!(!a.iter().any(|s| s.starts_with("label=")), "{a:?}");
        }
    }

    fn strs(v: Vec<OsString>) -> Vec<String> {
        v.into_iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect()
    }

    fn local(r: &ContainerReq, c: &Caps) -> Result<Vec<String>, Refusal> {
        argv(r, c, &RunnerArgs::local(TAG)).map(strs)
    }

    fn on_runner(r: &ContainerReq, c: &Caps) -> Result<Vec<String>, Refusal> {
        argv(
            r,
            c,
            &RunnerArgs::runner("drgnx-run", "hub1", "drgnx-runner-work-x1a.slice"),
        )
        .map(strs)
    }

    /// [D]
    #[test]
    fn argv_has_exactly_the_fixed_flags() {
        let a = local(&req(&["make", "test"]), &caps()).unwrap();
        let want: Vec<String> = [
            "run",
            "--rm",
            "--name",
            "drgnx-job-x1a",
            "--pull=never",
            "--userns=keep-id",
            "--cap-drop=all",
            "--security-opt=no-new-privileges",
            "--read-only",
            "--ulimit",
            "core=1",
            "--init",
            "--tmpfs",
            "/tmp",
            "--pids-limit",
            "512",
            "--memory",
            "4G",
            "--memory-swap",
            "4G",
            "--cpus",
            "2",
            "--oom-score-adj=1000",
            "--cgroup-conf=memory.oom.group=1",
            "--label",
            "drgnx.owner=0a1b2c3d",
            "--label",
            "drgnx.job=x1a",
            "--network=none",
            "-e",
            "GIT_NO_LAZY_FETCH=1",
            "-e",
            "DRGNX_JOB_DEADLINE",
            "-v",
            "/work/tree:/work:z",
            "-w",
            "/work",
            REF,
            "make",
            "test",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(a, want);
        // on a runner: the slice, the label and the runner's name, and nothing else changes before the mounts
        let r = on_runner(&req(&["make", "test"]), &caps()).unwrap();
        let at = r.iter().position(|s| s == "--network=none").unwrap();
        let mut head = want[..24].to_vec();
        head[3] = "drgnx-run-x1a".into();
        head.extend(
            [
                "--cgroup-parent=drgnx-runner-work-x1a.slice",
                "--label",
                "drgnx.runner=hub1",
                "--label",
                "drgnx.job=x1a",
            ]
            .map(String::from),
        );
        assert_eq!(r[..at], head[..]);
    }

    /// [D] `--memory-swap` is always `--memory`: a job never swaps (a keyed job's secret never reaches swap).
    #[test]
    fn swap_equals_memory() {
        for m in ["512M", "4G", "1T"] {
            let c = Caps {
                memory: m.into(),
                ..caps()
            };
            for a in [
                local(&req(&["ls"]), &c).unwrap(),
                on_runner(
                    &runner_req(&["ls"]),
                    &Caps {
                        memory: m.into(),
                        ..rcaps()
                    },
                )
                .unwrap(),
            ] {
                assert!(a.windows(2).any(|w| w == ["--memory", m]));
                assert!(a.windows(2).any(|w| w == ["--memory-swap", m]));
                assert_eq!(a.iter().filter(|s| s.starts_with("--memory")).count(), 2);
            }
        }
        // a limit podman would misread is refused
        for bad in ["", "0G", "4G --privileged", "G", "4GG"] {
            assert!(
                local(
                    &req(&["ls"]),
                    &Caps {
                        memory: bad.into(),
                        ..caps()
                    }
                )
                .is_err(),
                "{bad:?}"
            );
        }
    }

    fn with_feature(f: Feature, allowed: &[Feature]) -> Result<Vec<String>, Refusal> {
        let mut r = req(&["ls"]);
        r.features = vec![f];
        let mut ra = RunnerArgs::local(TAG);
        ra.allowed = allowed.to_vec();
        ra.render_node = Some("/dev/dri/renderD128".into());
        argv(&r, &caps(), &ra).map(strs)
    }

    /// [D] pure: each opt-in feature a runner allows becomes its podman argument; the same feature not allowed is
    /// refused, and so is one for a node that is not a render node.
    #[test]
    fn a_feature_maps_when_allowed_and_is_refused_otherwise() {
        for (f, arg) in [
            (Feature::Sandbox, "--security-opt=unmask=ALL"),
            (Feature::Udmabuf, "--device=/dev/udmabuf"),
            (Feature::Render, "--device=/dev/dri/renderD128"),
            (Feature::Kvm, "--device=/dev/kvm"),
        ] {
            let a = with_feature(f, &[f]).unwrap();
            assert!(a.iter().any(|s| s == arg), "{f:?}: {a:?}");
            let e = with_feature(f, &[]).unwrap_err();
            assert!(e.message.contains(f.name()), "{e:?}");
            // another feature's allowance is no allowance
            let other = if f == Feature::Kvm {
                Feature::Sandbox
            } else {
                Feature::Kvm
            };
            assert!(with_feature(f, &[other]).is_err(), "{f:?}");
        }
        let mut r = req(&["ls"]);
        r.features = vec![Feature::Render];
        let mut ra = RunnerArgs::local(TAG);
        ra.allowed = vec![Feature::Render];
        for bad in [
            None,
            Some("/dev/sda"),
            Some("/dev/dri/renderD1 --privileged"),
        ] {
            ra.render_node = bad.map(str::to_string);
            assert!(argv(&r, &caps(), &ra).is_err(), "{bad:?}");
        }
        assert_eq!(Feature::parse("udmabuf"), Some(Feature::Udmabuf));
        assert_eq!(Feature::parse("gpu"), None);
        for f in [Feature::BuildNet, Feature::Sandbox] {
            assert_eq!(Feature::parse(f.name()), Some(f));
        }
    }

    /// [D] pure (the hub-grammars build of 2026-12-13: "bwrap: Can't mount devpts on /dev/pts: Permission denied" on the
    /// desktop runner): the `sandbox` feature gives the container what a namespace sandbox needs, the unmasked paths and
    /// no SELinux confinement, and still drops every capability and keeps `no-new-privileges`
    #[test]
    fn the_sandbox_feature_gives_a_namespace_sandbox_what_it_needs() {
        let a = with_feature(Feature::Sandbox, &[Feature::Sandbox]).unwrap();
        for arg in [
            "--security-opt=unmask=ALL",
            "--security-opt=label=disable",
            "--cap-drop=all",
            "--security-opt=no-new-privileges",
        ] {
            assert!(a.iter().any(|s| s == arg), "{arg}: {a:?}");
        }
        // a job without the feature has neither of the two the feature adds
        let plain = with_feature_none();
        for arg in ["--security-opt=unmask=ALL", "--security-opt=label=disable"] {
            assert!(!plain.iter().any(|s| s == arg), "{arg}: {plain:?}");
        }
    }

    fn with_feature_none() -> Vec<String> {
        let r = req(&["ls"]);
        strs(argv(&r, &caps(), &RunnerArgs::local(TAG)).unwrap())
    }

    /// [D] pure: the hub's rows allow a project its own features and every project's `*` rows; `kvm` for one project
    /// also needs the runner's own list naming it.
    #[test]
    fn a_runner_allows_what_the_hub_and_its_own_config_both_say() {
        let rows = |v: &[(&str, Feature)]| -> Vec<(String, Feature)> {
            v.iter().map(|(p, f)| (p.to_string(), *f)).collect()
        };
        let own = |v: &[&str]| -> Vec<String> { v.iter().map(|s| s.to_string()).collect() };
        let r = rows(&[
            ("a", Feature::Render),
            ("b", Feature::Sandbox),
            ("a", Feature::Kvm),
        ]);
        assert_eq!(allowed_for("a", &r, &[], false), [Feature::Render]);
        assert_eq!(allowed_for("a", &r, &own(&["b"]), false), [Feature::Render]);
        assert_eq!(
            allowed_for("a", &r, &own(&["a"]), false),
            [Feature::Render, Feature::Kvm]
        );
        assert_eq!(allowed_for("c", &r, &own(&["c"]), false), []);
        // a `mine` runner's kvm for every project needs nothing of the runner's
        assert_eq!(
            allowed_for("c", &rows(&[("*", Feature::Kvm)]), &[], false),
            [Feature::Kvm]
        );
    }

    /// [D] pure: `runner.conf` names the projects that may have kvm; other lines, sections and bad names are ignored.
    #[test]
    fn the_runner_conf_lists_the_kvm_projects() {
        let t = "# a runner\n[other]\nkvm = [\"x\"]\n[features]\nkvm = [\"a\", \"b-1\" , \"bad name\", \"\"]\n";
        assert_eq!(kvm_projects(t), ["a", "b-1"]);
        assert!(kvm_projects("[features]\nrender = [\"a\"]\n").is_empty());
        assert!(kvm_projects("").is_empty());
    }

    /// [D] pure: the network feature belongs to an artifact build; a container job that names it is refused even
    /// when allowed, and a job that names no feature gets no device and no unmask.
    #[test]
    fn build_net_is_never_a_container_job_feature() {
        assert!(with_feature(Feature::BuildNet, &[Feature::BuildNet]).is_err());
        let a = local(&req(&["ls"]), &caps()).unwrap();
        assert!(
            !a.iter()
                .any(|s| s.starts_with("--device") || s.contains("unmask"))
        );
    }

    /// [D] Locally the worktree is the one mount.
    #[test]
    fn only_the_worktree_is_mounted() {
        let a = local(&req(&["ls"]), &caps()).unwrap();
        assert_eq!(a.iter().filter(|s| *s == "-v").count(), 1);
        assert!(
            !a.iter()
                .any(|s| s.starts_with("--mount") || s.starts_with("--volume"))
        );
        assert!(
            !a.iter()
                .any(|s| s == "--privileged" || s.starts_with("--device"))
        );
        for bad in ["/a:/etc:rw", "/a,b", "rel/path"] {
            let mut r = req(&["ls"]);
            r.worktree = bad.into();
            assert!(local(&r, &caps()).is_err(), "{bad}");
        }
    }

    /// [D] (Task 10) No argv the builder makes names a build tool's job count: `{jobs}` and the jobserver size a job's
    /// parallelism, never an env var of the argv builder's own.
    #[test]
    fn no_cargo_env_in_any_argv() {
        let mut served = runner_req(&["make"]);
        let m = served.runner.as_mut().unwrap();
        m.git_ro = Some(git_ro_at("/r/jobs/x1a.1/git"));
        // the `.git` mountpoint needs the attempt's own layer
        m.writes_tree = true;
        m.jobserver = Some("/r/jobserver/pool".into());
        for a in [
            on_runner(&served, &rcaps()).unwrap(),
            on_runner(&runner_req(&["make"]), &rcaps()).unwrap(),
            local(&req(&["make"]), &caps()).unwrap(),
        ] {
            assert!(!a.iter().any(|s| s.contains("CARGO_BUILD_JOBS")), "{a:?}");
        }
    }

    /// [D] (Task 9) A job without `git = "ro"` sees no git dir: no mount and no `GIT_DIR` or `GIT_WORK_TREE`, and the
    /// slot itself holds no `.git`; the job asks for one only through its pack.
    #[test]
    fn a_job_without_git_ro_sees_no_git_dir() {
        let a = on_runner(&runner_req(&["make"]), &rcaps()).unwrap();
        assert!(!a.iter().any(|s| s.contains(GIT_DIR_INSIDE)), "{a:?}");
        assert!(
            !a.iter()
                .any(|s| s.starts_with("GIT_DIR") || s.starts_with("GIT_WORK_TREE")),
            "{a:?}"
        );
        // every job stops a lazy fetch from reaching out through a git dir it was given
        assert!(
            a.windows(2).any(|w| w == ["-e", "GIT_NO_LAZY_FETCH=1"]),
            "{a:?}"
        );
    }

    /// A `git = "ro"` job's git dir at DIR, with the mirror's objects at a path beside it.
    fn git_ro_at(dir: &str) -> crate::gitro::GitRo {
        crate::gitro::GitRo {
            dir: dir.into(),
            objects: "/r/git/drgnx-4a7b59f6/objects".into(),
        }
    }

    /// [D] (Task 9; the proof run of 2026-12-13) A `git = "ro"` job gets its git dir read-only as the source's own `.git`
    /// (`/work/.git`, where git finds it by itself), and the mirror's objects its alternates name, read-only at the inside
    /// path (a host path is not in the container: `git log` failed with "unable to normalize alternate object path"); no
    /// other mount changes. No variable of the job's environment names a repository: a `GIT_DIR` reached every child, and a
    /// test's own `git init` wrote into the read-only dir (`cannot copy ... to '/gitdir/description'`, 375 tests).
    #[test]
    fn a_git_ro_dir_is_mounted_read_only_as_the_sources_dot_git() {
        let mut r = runner_req(&["git", "describe"]);
        r.runner.as_mut().unwrap().git_ro = Some(git_ro_at("/r/jobs/x1a.1/git"));
        // the mountpoint is made in the attempt's own layer: a source mounted read-only has none
        assert!(on_runner(&r, &rcaps()).is_err(), "no layer, no mountpoint");
        r.runner.as_mut().unwrap().writes_tree = true;
        let a = on_runner(&r, &rcaps()).unwrap();
        assert!(
            a.windows(2)
                .any(|w| w == ["-v", "/r/jobs/x1a.1/git:/work/.git:ro,z"]),
            "{a:?}"
        );
        let objects = format!(
            "/r/git/drgnx-4a7b59f6/objects:{}:ro,z",
            crate::gitro::GIT_OBJECTS_INSIDE
        );
        assert!(a.windows(2).any(|w| w == ["-v", objects.as_str()]), "{a:?}");
        // no `GIT_DIR`, `GIT_WORK_TREE` or any other variable that names a repository (`GIT_NO_LAZY_FETCH` is a switch)
        let named: Vec<&String> = a
            .windows(2)
            .filter(|w| w[0] == "-e")
            .map(|w| &w[1])
            .filter(|v| v.starts_with("GIT_") && !v.starts_with("GIT_NO_LAZY_FETCH="))
            .collect();
        assert!(named.is_empty(), "{named:?}");
        // a path podman would read as more than one value is refused
        r.runner.as_mut().unwrap().git_ro = Some(git_ro_at("/r/jobs/x1a.1/git:rw"));
        assert!(on_runner(&r, &rcaps()).is_err());
    }

    /// [D] (Task 10a) A job that takes part in the jobserver gets the fifo and the flags that name it, and no other
    /// job does.
    #[test]
    fn a_jobserver_job_gets_the_fifo_and_makeflags() {
        let mut r = runner_req(&["make"]);
        r.runner.as_mut().unwrap().jobserver = Some("/r/jobserver/pool".into());
        let a = on_runner(&r, &rcaps()).unwrap();
        assert!(
            a.windows(2)
                .any(|w| w == ["-v", "/r/jobserver/pool:/jobserver:rw,z"]),
            "{a:?}"
        );
        // one standard variable: a tool that reads another name takes it from its preset's `env`
        assert!(
            a.windows(2)
                .any(|w| w == ["-e", "MAKEFLAGS=--jobserver-auth=fifo:/jobserver"]),
            "{a:?}"
        );
        let none = on_runner(&runner_req(&["make"]), &rcaps()).unwrap();
        assert!(!none.iter().any(|s| s.contains("jobserver")), "{none:?}");
    }

    /// A cache folder is shared by the project's jobs that run at once (a compiler cache of a clippy, a build and a doctest
    /// job). `Z` gives the folder this container's own SELinux label and takes the label from every other running job,
    /// which then cannot make a new file in it (sccache: `failed to create directory /cache/sccache/preprocessor:
    /// Permission denied`). So a cache mounts with `z`, the label all containers share.
    #[test]
    fn a_cache_mounts_with_the_shared_selinux_label() {
        let mut r = runner_req(&["make"]);
        r.runner.as_mut().unwrap().caches.push(CacheMount {
            host: "/r/cache/p/public/author/sccache".into(),
            inside: "/cache/sccache".into(),
            gate_ro: Some(("/r/cache/p/public/gate/sccache".into(), "sccache".into())),
        });
        let a = on_runner(&r, &rcaps()).unwrap();
        let cache_mounts: Vec<&String> = a
            .windows(2)
            .filter(|w| w[0] == "-v" && w[1].contains(":/cache"))
            .map(|w| &w[1])
            .collect();
        assert_eq!(cache_mounts.len(), 3, "{a:?}");
        for m in cache_mounts {
            assert!(
                m.ends_with(",z"),
                "{m} must carry the shared label `z`: {a:?}"
            );
        }
    }

    /// [D] A runner job's mounts are exactly the design's set: the source `ro,z` (`rw,Z` for a private copy), the
    /// target, each cache, the key socket and helper; a grant adds no mount. No other `-v`.
    #[test]
    fn runner_argv_mounts_exactly_the_set() {
        let mounts = |a: &[String]| -> Vec<String> {
            a.windows(2)
                .filter(|w| w[0] == "-v")
                .map(|w| w[1].clone())
                .collect()
        };
        let a = on_runner(&runner_req(&["make"]), &rcaps()).unwrap();
        assert_eq!(
            mounts(&a),
            [
                "/r/slots/k1:/work:ro,z",
                "/r/slots/k1-target:/outputs/target:rw,Z",
                "/r/cache/p/public/cargo:/cache/cargo:rw,z",
                "/r/bin/0.1.0/drgnx-key:/run/drgnx/key:ro,Z",
            ]
        );
        // the output's variable is the stage's own `env` (from its preset): the builder sets none
        assert!(!a.iter().any(|s| s.contains("TARGET_DIR")), "{a:?}");
        // the job's deadline passes through from job-exec's environment (design §5.7)
        assert!(
            a.windows(2).any(|w| w == ["-e", "DRGNX_JOB_DEADLINE"]),
            "{a:?}"
        );
        assert!(!a.iter().any(|s| s.starts_with("--mount")
            || s.starts_with("--volume")
            || s.starts_with("--device")));
        // a writer gets its private copy read-write; no keys, no caches: those mounts go
        let mut r = runner_req(&["make"]);
        let m = r.runner.as_mut().unwrap();
        m.writes_tree = true;
        m.caches.clear();
        r.keys = None;
        r.net = true;
        let a = on_runner(&r, &rcaps()).unwrap();
        assert_eq!(
            mounts(&a),
            [
                "/r/slots/k1:/work:rw,Z",
                "/r/slots/k1-target:/outputs/target:rw,Z"
            ]
        );
        // [D] (step 9: the rust build red at /work/Cargo.lock, pnpm's per-package node_modules) a stage with its own
        // layer mounts the slot as that layer's read-only lower one: what it writes goes to the attempt's upper folder
        let mut r = runner_req(&["make"]);
        r.runner.as_mut().unwrap().overlay = Some(Overlay {
            upper: "/r/jobs/x1a.1/tree.upper".into(),
            work: "/r/jobs/x1a.1/tree.work".into(),
        });
        let a = on_runner(&r, &rcaps()).unwrap();
        assert_eq!(
            mounts(&a)[0],
            "/r/slots/k1:/work:O,upperdir=/r/jobs/x1a.1/tree.upper,workdir=/r/jobs/x1a.1/tree.work"
        );
        // a private copy is written in place: no layer over it
        r.runner.as_mut().unwrap().writes_tree = true;
        let a = on_runner(&r, &rcaps()).unwrap();
        assert_eq!(mounts(&a)[0], "/r/slots/k1:/work:rw,Z");
        // a cache that would shadow the source, an output or our sockets, or climb out, is refused
        for inside in [
            "/work",
            "/work/x",
            "/outputs",
            "/outputs/target",
            "/run/drgnx/x",
            "cache",
            "/a/../work",
            "/a:b",
            "/tmp",
        ] {
            let mut r = runner_req(&["make"]);
            r.runner.as_mut().unwrap().caches[0].inside = inside.into();
            assert!(on_runner(&r, &rcaps()).is_err(), "{inside}");
        }
        // a slice or hub id podman would read as more than one value is refused (unkeyed: no sidecar name to match)
        let mut unkeyed = runner_req(&["ls"]);
        unkeyed.keys = None;
        for (slice, hub) in [
            ("x.slice --privileged", "h"),
            ("x", "h"),
            ("x.slice", "h,i"),
            ("x.slice", "-h"),
        ] {
            assert!(
                argv(
                    &unkeyed,
                    &caps(),
                    &RunnerArgs::runner("drgnx-run", hub, slice)
                )
                .is_err(),
                "{slice} {hub}"
            );
        }
    }

    /// [D]
    #[test]
    fn image_off_the_list_refused() {
        let mut r = req(&["ls"]);
        r.image = "evil".into();
        let e = local(&r, &caps()).unwrap_err();
        assert!(
            e.message.contains("agents-container-images"),
            "{}",
            e.message
        );
        r.image = REF.into();
        assert!(local(&r, &caps()).is_err());
        let mut c = caps();
        c.images[0].image = "registry.example/tools:latest".into();
        assert!(local(&req(&["ls"]), &c).is_err());
        assert!(
            local(
                &req(&["ls"]),
                &Caps {
                    images: vec![],
                    ..caps()
                }
            )
            .is_err()
        );
    }

    /// [D] What follows the image is the job's command, and never a podman option, local or on a runner.
    #[test]
    fn argv_after_the_image_never_reaches_podman_options() {
        let nasty = ["--privileged", "-v", "/:/host", "--network=host", "--rm"];
        for (a, mounts) in [
            (local(&req(&nasty), &caps()).unwrap(), 1),
            (on_runner(&runner_req(&nasty), &rcaps()).unwrap(), 4),
        ] {
            let at = a.iter().position(|s| s == REF).unwrap();
            assert_eq!(a[at + 1..], nasty.map(String::from));
            assert!(
                a[..at]
                    .iter()
                    .all(|s| !s.contains("host") && s != "--privileged")
            );
            assert_eq!(a[..at].iter().filter(|s| *s == "-v").count(), mounts);
        }
        assert!(local(&req(&[]), &caps()).is_err());
    }

    /// [D]
    #[test]
    fn network_none_unless_granted() {
        let a = local(&req(&["ls"]), &caps()).unwrap();
        assert!(a.contains(&"--network=none".to_string()));
        let mut r = req(&["ls"]);
        r.net = true;
        let a = local(&r, &caps()).unwrap();
        assert!(a.contains(&"--network=container:drgnx-px-0a1b2c3d-x1a".to_string()));
        assert!(!a.contains(&"--network=none".to_string()));
        assert_eq!(a.iter().filter(|s| s.starts_with("--network")).count(), 1);
        // a sidecar that is not this job's own is never joined: another job's, another hub's, a host network
        for other in ["drgnx-px-0a1b2c3d-x1b", "drgnx-px-ffffffff-x1a", "host", ""] {
            let c = Caps {
                proxy: Some(JobNet {
                    sidecar: other.into(),
                }),
                ..caps()
            };
            assert!(local(&r, &c).is_err(), "{other:?}");
        }
        // a grant with no proxy is refused, never turned into the host's network
        assert!(
            local(
                &r,
                &Caps {
                    proxy: None,
                    ..caps()
                }
            )
            .is_err()
        );
    }

    /// The flags of a networked job in order, for NAME, the labels and the sidecar it joins.
    fn networked(name: &str, between: &[&str], labels: [&str; 2], sidecar: &str) -> Vec<String> {
        let mut v: Vec<&str> = vec![
            "run",
            "--rm",
            "--name",
            name,
            "--pull=never",
            "--userns=keep-id",
            "--cap-drop=all",
            "--security-opt=no-new-privileges",
            "--read-only",
            "--ulimit",
            "core=1",
            "--init",
            "--tmpfs",
            "/tmp",
            "--pids-limit",
            "512",
            "--memory",
            "4G",
            "--memory-swap",
            "4G",
            "--cpus",
            "2",
            "--oom-score-adj=1000",
            "--cgroup-conf=memory.oom.group=1",
        ];
        v.extend(between);
        v.extend(["--label", labels[0], "--label", labels[1]]);
        let net = format!("--network=container:{sidecar}");
        v.push(&net);
        v.extend([
            "-e",
            "GIT_NO_LAZY_FETCH=1",
            "-e",
            "DRGNX_JOB_DEADLINE",
            "-v",
            "/work/tree:/work:z",
            "-w",
            "/work",
            "-e",
            "HTTP_PROXY=http://127.0.0.1:3128",
            "-e",
            "HTTPS_PROXY=http://127.0.0.1:3128",
            "-e",
            "http_proxy=http://127.0.0.1:3128",
            "-e",
            "https_proxy=http://127.0.0.1:3128",
            "-e",
            "NO_PROXY=localhost,127.0.0.1,::1",
            "-e",
            "no_proxy=localhost,127.0.0.1,::1",
            REF,
            "ls",
            "-l",
        ]);
        v.iter().map(|s| s.to_string()).collect()
    }

    /// [D] A job granted network joins its sidecar's namespace and nothing else changes: no `--dns`, no `--sysctl`,
    /// no network mount, no entrypoint, the six proxy variables on the sidecar's loopback.
    #[test]
    fn a_networked_job_has_exactly_these_flags() {
        let mut r = req(&["ls", "-l"]);
        r.net = true;
        assert_eq!(
            local(&r, &caps()).unwrap(),
            networked(
                "drgnx-job-x1a",
                &[],
                ["drgnx.owner=0a1b2c3d", "drgnx.job=x1a"],
                "drgnx-px-0a1b2c3d-x1a"
            )
        );
        assert_eq!(
            on_runner(&r, &rcaps()).unwrap(),
            networked(
                "drgnx-run-x1a",
                &["--cgroup-parent=drgnx-runner-work-x1a.slice"],
                ["drgnx.runner=hub1", "drgnx.job=x1a"],
                "drgnx-run-px-x1a"
            )
        );
        let a = local(&r, &caps()).unwrap();
        for never in [
            "--dns",
            "--dns=none",
            "--add-host",
            "--entrypoint",
            "--sysctl",
        ] {
            assert!(!a.iter().any(|s| s.starts_with(never)), "{never}");
        }
    }

    /// [D] A job without a grant is today's argv, plus the owner's labels, whether or not caps hold a sidecar.
    #[test]
    fn a_job_without_network_is_unchanged() {
        let a = local(&req(&["ls", "-l"]), &caps()).unwrap();
        let none = Caps {
            proxy: None,
            ..caps()
        };
        assert_eq!(a, local(&req(&["ls", "-l"]), &none).unwrap());
        let mut want = networked(
            "drgnx-job-x1a",
            &[],
            ["drgnx.owner=0a1b2c3d", "drgnx.job=x1a"],
            "unused",
        );
        // the proxy variables go, each with its `-e`
        let proxy = |s: &String| s.contains("PROXY") || s.contains("_proxy");
        let mut i = 0;
        while i + 1 < want.len() {
            if want[i] == "-e" && proxy(&want[i + 1]) {
                want.drain(i..i + 2);
            } else {
                i += 1;
            }
        }
        let at = want
            .iter()
            .position(|s| s.starts_with("--network"))
            .unwrap();
        want[at] = "--network=none".into();
        assert_eq!(a, want);
        // without job labels: exactly the argv from before the relay
        let mut ra = RunnerArgs::local(TAG);
        ra.job_labels = false;
        let b = argv(&req(&["ls", "-l"]), &none, &ra).map(strs).unwrap();
        assert!(!b.iter().any(|s| s.starts_with("drgnx.")));
        // no labels and no deadline
        assert_eq!(b.len() + 6, a.len());
    }

    /// [D] The proxy variables never exempt the reserved name the host's grants use: that name goes through the proxy.
    #[test]
    fn no_proxy_never_names_the_reserved_host() {
        let mut r = req(&["ls"]);
        r.net = true;
        for a in [
            local(&r, &caps()).unwrap(),
            on_runner(&r, &rcaps()).unwrap(),
        ] {
            let vars: Vec<&String> = a
                .iter()
                .filter(|s| s.starts_with("NO_PROXY=") || s.starts_with("no_proxy="))
                .collect();
            assert_eq!(vars.len(), 2);
            for v in vars {
                assert!(!v.contains("host.drgnx.internal"), "{v}");
                assert_eq!(v.split_once('=').unwrap().1, "localhost,127.0.0.1,::1");
            }
        }
    }

    /// [D] A keyed job granted network still runs `drgnx-key` as the entrypoint: nothing else sits before it.
    #[test]
    fn a_keyed_networked_job_keeps_drgnx_key_as_entrypoint() {
        let mut r = runner_req(&["cargo", "publish"]);
        r.keys.as_mut().unwrap().vars = vec![("CRATES_IO".into(), "CARGO_REGISTRY_TOKEN".into())];
        r.net = true;
        let a = on_runner(&r, &rcaps()).unwrap();
        let image = a.iter().position(|s| s == REF).unwrap();
        assert_eq!(a[image - 2..image], ["--entrypoint", "/run/drgnx/key"]);
        assert_eq!(a.iter().filter(|s| *s == "--entrypoint").count(), 1);
        assert_eq!(
            a[image + 1..],
            [
                "exec",
                "CRATES_IO=CARGO_REGISTRY_TOKEN",
                "--",
                "cargo",
                "publish"
            ]
        );
        assert!(a.contains(&"--network=container:drgnx-run-px-x1a".to_string()));
    }

    fn sidecar(ra: &RunnerArgs, job: &str) -> Result<Vec<String>, Refusal> {
        let n = net_names(ra, job)?;
        sidecar_argv(&n, ra, "localhost/drgnx-px:0123456789abcdef", false).map(strs)
    }

    /// [D] The sidecar: attached, no tty, the detach keys off (a one-byte read of the default sequence must not detach
    /// the channel), `nobody` in podman's own user namespace (no `keep-id`), no network at all, nothing mounted.
    #[test]
    fn the_sidecar_has_exactly_these_flags() {
        let tail = |name: &str| -> Vec<String> {
            [
                "--network=none",
                "--name",
                name,
                "localhost/drgnx-px:0123456789abcdef",
                "--listen",
                "127.0.0.1:3128",
                "--job-ip",
                "127.0.0.1",
            ]
            .map(String::from)
            .to_vec()
        };
        let head: Vec<String> = [
            "run",
            "-i",
            "--rm",
            "--pull=never",
            "--log-driver=none",
            "--detach-keys=",
            "--user",
            "65534:65534",
            "--cap-drop=all",
            "--security-opt=no-new-privileges",
            "--read-only",
            "--pids-limit",
            "32",
            "--memory",
            "128m",
            "--memory-swap",
            "128m",
            "--cpus",
            "1",
            "--ulimit",
            "core=1",
        ]
        .map(String::from)
        .to_vec();
        let want = |mid: &[&str], name: &str| -> Vec<String> {
            let mut v = head.clone();
            v.extend(mid.iter().map(|s| s.to_string()));
            v.extend(tail(name));
            v
        };
        assert_eq!(
            sidecar(&RunnerArgs::local(TAG), "x1a").unwrap(),
            want(
                &[
                    "--label",
                    "drgnx.owner=0a1b2c3d",
                    "--label",
                    "drgnx.job=x1a"
                ],
                "drgnx-px-0a1b2c3d-x1a"
            )
        );
        assert_eq!(
            sidecar(
                &RunnerArgs::runner("drgnx-run", "hub1", "drgnx-runner-work-x1a.slice"),
                "x1a"
            )
            .unwrap(),
            want(
                &[
                    "--cgroup-parent=drgnx-runner-work-x1a.slice",
                    "--label",
                    "drgnx.runner=hub1",
                    "--label",
                    "drgnx.job=x1a"
                ],
                "drgnx-run-px-x1a"
            )
        );
        let a = sidecar(&RunnerArgs::local(TAG), "x1a").unwrap();
        for never in [
            "-t",
            "--tty",
            "--userns=keep-id",
            "-v",
            "--dns",
            "--sysctl",
            "--entrypoint",
        ] {
            assert!(
                !a.iter().any(|s| s == never || s.starts_with(never)),
                "{never}"
            );
        }
        // an image podman would read as an option is refused
        let ra = RunnerArgs::local(TAG);
        let n = net_names(&ra, "x1a").unwrap();
        for bad in ["", "-v", "a b"] {
            assert!(sidecar_argv(&n, &ra, bad, false).is_err(), "{bad:?}");
        }
        // a keyed job's sidecar also takes its keys' listener: `--keys`, last
        let k = strs(sidecar_argv(&n, &ra, "localhost/drgnx-px:0123456789abcdef", true).unwrap());
        let mut plain = a.clone();
        plain.extend(["--keys".into(), KEY_NAME.into()]);
        assert_eq!(k, plain);
    }

    /// [D] The laptop is a hub and a runner at once, with jobs of the same id: no container name is shared, and a
    /// runner whose prefix would reach the hub's names or another runner's sidecars is refused.
    #[test]
    fn hub_and_runner_names_never_collide() {
        let hub = RunnerArgs::local(TAG);
        let run = RunnerArgs::runner("drgnx-run", "h1", "drgnx-runner-work-x1.slice");
        let mut names = vec![
            name_of(&hub.name_prefix, "x1").unwrap(),
            net_names(&hub, "x1").unwrap().sidecar,
            name_of(&run.name_prefix, "x1").unwrap(),
            net_names(&run, "x1").unwrap().sidecar,
        ];
        assert_eq!(
            names,
            [
                "drgnx-job-x1",
                "drgnx-px-0a1b2c3d-x1",
                "drgnx-run-x1",
                "drgnx-run-px-x1"
            ]
        );
        names.sort();
        names.dedup();
        assert_eq!(names.len(), 4);
        // two hubs differ by tag
        assert_ne!(
            net_names(&hub, "x1").unwrap().sidecar,
            net_names(&RunnerArgs::local("ffffffff"), "x1")
                .unwrap()
                .sidecar
        );
        // the labels tell hub and runner apart
        assert_eq!(
            net_names(&hub, "x1").unwrap().labels,
            ["drgnx.owner=0a1b2c3d", "drgnx.job=x1"]
        );
        assert_eq!(
            net_names(&run, "x1").unwrap().labels,
            ["drgnx.runner=h1", "drgnx.job=x1"]
        );
        // prefixes that would make a runner's names the hub's, or another runner's sidecars
        for prefix in ["drgnx-job", "drgnx-px-0a1b2c3d", "drgnx-run-px", "px"] {
            let ra = RunnerArgs::runner(prefix, "h1", "s.slice");
            assert!(net_names(&ra, "x1").is_err(), "{prefix}");
        }
        // a job id or an owner podman would read as more than a name
        assert!(net_names(&hub, "x 1").is_err());
        assert!(net_names(&RunnerArgs::local("a b"), "x1").is_err());
        assert!(net_names(&RunnerArgs::local("-a"), "x1").is_err());
    }

    /// [D]
    #[test]
    fn the_name_is_the_prefix_and_a_plain_id() {
        assert_eq!(name_of(LOCAL_PREFIX, "x1a2").unwrap(), "drgnx-job-x1a2");
        assert_eq!(name_of("bld-run-", "x1").unwrap(), "bld-run-x1");
        for bad in ["", "a b", "a/b", "-rm", "a,b"] {
            assert!(name_of(LOCAL_PREFIX, bad).is_err(), "{bad:?}");
        }
        assert!(name_of("-x", "a").is_err());
    }

    /// [D] The caps hold only where podman reports cgroup v2, the systemd manager and the memory, pids and cpu
    /// controllers; anything else (the cgroupfs fallback with no user session above all) is refused with the reason.
    #[test]
    fn caps_hold_only_on_v2_with_systemd_and_the_controllers() {
        let info = |v: &str, m: &str, c: &[&str]| serde_json::json!({"host": {"cgroupVersion": v, "cgroupManager": m, "cgroupControllers": c}});
        let all = ["cpuset", "cpu", "io", "memory", "pids"];
        limits_enforced(&info("v2", "systemd", &all)).unwrap();
        let e = limits_enforced(&info("v2", "cgroupfs", &all)).unwrap_err();
        assert!(
            e.message().contains("cgroupfs") && e.message().contains("enable-linger"),
            "{e}"
        );
        let e = limits_enforced(&info("v1", "systemd", &all)).unwrap_err();
        assert!(e.message().contains("cgroup v1"), "{e}");
        let e = limits_enforced(&info("v2", "systemd", &["cpu", "memory"])).unwrap_err();
        assert!(e.message().contains("pids"), "{e}");
        assert!(limits_enforced(&serde_json::json!({})).is_err());
    }

    /// [D]
    #[test]
    fn podman_info_that_fails_refuses_the_job() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let p = d.path().join("podman");
            hlaup::write(b, &p, "#!/bin/sh\necho 'no session' >&2; exit 125\n").unwrap();
            let e = check_limits(b, &p, &[], Duration::from_secs(10)).unwrap_err();
            assert!(
                e.message().contains("no session") && e.message().contains("refused"),
                "{e}"
            );
        })
        .unwrap();
    }

    const KEY: &str = "ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12";
    const IMG_ID: &str = "0123456789abcdef0123456789abcdef";

    fn key() -> forseti::ArtifactKey {
        forseti::ArtifactKey(KEY.into())
    }

    fn with_runner(f: impl FnOnce(&mut RunnerMounts)) -> ContainerReq {
        let mut r = runner_req(&["ls"]);
        r.keys = None;
        f(r.runner.as_mut().unwrap());
        r
    }

    /// [D] A command artifact is a read-only mount at its `/art/NAME`, relabelled shared (`z`).
    #[test]
    fn a_command_artifact_mounts_read_only_at_its_placeholder() {
        let r = with_runner(|m| {
            m.uses = vec![UseMount::Dir {
                host: "/r/artifacts/p@gate@command@k".into(),
                name: "hub-bin".into(),
            }]
        });
        let a = on_runner(&r, &rcaps()).unwrap();
        assert!(
            a.iter()
                .any(|s| s == "/r/artifacts/p@gate@command@k:/art/hub-bin:ro,z"),
            "{a:?}"
        );
        // a name that is not a plain word is refused
        for bad in ["a/b", "..", "a:b", "", "a,b"] {
            let r = with_runner(|m| {
                m.uses = vec![UseMount::Dir {
                    host: "/r/artifacts/x".into(),
                    name: bad.into(),
                }]
            });
            assert!(on_runner(&r, &rcaps()).is_err(), "{bad:?}");
        }
    }

    /// [D] A `cow` use is an overlay volume over the committed folder with its upper and work folders of the attempt's
    /// own: the artifact is never mounted writable, so a write lands in the upper folder and the artifact stays as it
    /// was. A path the option string cannot hold safely is refused.
    #[test]
    fn cow_leaves_the_artifact_unchanged() {
        let cow = |upper: &str, at: Option<&str>| {
            with_runner(|m| {
                m.uses = vec![UseMount::Cow {
                    host: "/r/artifacts/p@gate@fetch@k".into(),
                    name: "deps".into(),
                    at: at.map(String::from),
                    upper: upper.into(),
                    work: "/r/jobs/j.1/cow/deps/work".into(),
                }]
            })
        };
        let a = on_runner(&cow("/r/jobs/j.1/cow/deps/upper", None), &rcaps()).unwrap();
        let want = "/r/artifacts/p@gate@fetch@k:/art/deps:O,upperdir=/r/jobs/j.1/cow/deps/upper,workdir=/r/jobs/j.1/cow/deps/work";
        assert!(a.iter().any(|s| s == want), "{a:?}");
        assert!(
            !a.iter()
                .any(|s| s.starts_with("/r/artifacts/p@gate@fetch@k:") && s.contains(":rw")),
            "the artifact is never a writable bind: {a:?}"
        );
        for bad in ["/r/a,b", "/r/a:b", "rel/upper"] {
            assert!(
                on_runner(&cow(bad, None), &rcaps()).is_err(),
                "upper {bad:?}"
            );
        }
    }

    /// [D] An `at` use is mounted at its path under the job's tree (`/work/AT`), read-only or `cow`; an `at` that leaves
    /// the tree, or holds a character the mount option cannot, is refused.
    #[test]
    fn at_mounts_inside_the_tree() {
        let ro = |at: &str| {
            with_runner(|m| {
                m.uses = vec![UseMount::At {
                    host: "/r/artifacts/p@gate@fetch@k".into(),
                    name: "deps".into(),
                    at: at.into(),
                }]
            })
        };
        let a = on_runner(&ro("vendor/crates"), &rcaps()).unwrap();
        assert!(
            a.iter()
                .any(|s| s == "/r/artifacts/p@gate@fetch@k:/work/vendor/crates:ro,z"),
            "{a:?}"
        );
        for bad in ["..", "a/../b", "/abs", "a:b", "a,b", "", "a//b"] {
            assert!(on_runner(&ro(bad), &rcaps()).is_err(), "{bad:?}");
        }
        let cow = with_runner(|m| {
            m.uses = vec![UseMount::Cow {
                host: "/r/artifacts/p@gate@fetch@k".into(),
                name: "deps".into(),
                at: Some("vendor".into()),
                upper: "/r/u".into(),
                work: "/r/w".into(),
            }]
        });
        let a = on_runner(&cow, &rcaps()).unwrap();
        assert!(
            a.iter()
                .any(|s| s
                    == "/r/artifacts/p@gate@fetch@k:/work/vendor:O,upperdir=/r/u,workdir=/r/w"),
            "{a:?}"
        );
    }

    /// [D] (`tmp = "disk"`) A job's `/tmp` is a tmpfs unless its pack puts it on disk: then a host folder is mounted
    /// there `rw,Z` and the tmpfs is gone, so a big fixture is no memory. The folder must be a plain absolute path.
    #[test]
    fn tmp_on_disk_mounts_a_host_folder_in_place_of_the_tmpfs() {
        let r = with_runner(|_| {});
        let a = on_runner(&r, &rcaps()).unwrap();
        let tmpfs = a.iter().position(|s| s == "--tmpfs").unwrap();
        assert_eq!(a[tmpfs + 1], "/tmp");
        assert!(!a.iter().any(|s| s.ends_with(":/tmp:rw,Z")), "{a:?}");
        let mut ra = RunnerArgs::runner("drgnx-run", "hub1", "drgnx-runner-work-x1a.slice");
        ra.tmp = Some("/r/jobs/x1a.1/tmp".into());
        let a = strs(argv(&r, &rcaps(), &ra).unwrap());
        assert!(!a.iter().any(|s| s == "--tmpfs"), "{a:?}");
        assert!(
            a.iter().any(|s| s == "/r/jobs/x1a.1/tmp:/tmp:rw,Z"),
            "{a:?}"
        );
        for bad in ["rel/tmp", "/r/a:b", "/r/a,b"] {
            ra.tmp = Some(bad.into());
            assert!(argv(&r, &rcaps(), &ra).is_err(), "{bad:?}");
        }
    }

    /// [D] (Task 32) A job's container dumps no core (`--ulimit core=1`: a piped `core_pattern` honours 1, not 0, so a
    /// crashing child ends at once and does not read as a hang) and has an init as PID 1, which reaps what its job
    /// orphans, before the image.
    #[test]
    fn a_job_container_has_no_core_dump_and_an_init() {
        let r = with_runner(|_| {});
        let a = on_runner(&r, &rcaps()).unwrap();
        let image = a.iter().position(|s| s == REF).expect("the image");
        let u = a.iter().position(|s| s == "--ulimit").expect("--ulimit");
        assert_eq!(a[u + 1], "core=1", "{a:?}");
        let i = a.iter().position(|s| s == "--init").expect("--init");
        assert!(u < image && i < image, "{a:?}");
    }

    /// [D] An image used `ro` is mounted from the image store read-only.
    #[test]
    fn an_image_ro_use_mounts_the_image_read_only() {
        let r = with_runner(|m| {
            m.uses = vec![UseMount::Image {
                id: IMG_ID.into(),
                name: "tc".into(),
            }]
        });
        let a = on_runner(&r, &rcaps()).unwrap();
        let want = format!("type=image,source={IMG_ID},destination=/art/tc,rw=false");
        assert!(a.iter().any(|s| s == &want), "{a:?}");
        let r = with_runner(|m| {
            m.uses = vec![UseMount::Image {
                id: "not-an-id".into(),
                name: "tc".into(),
            }]
        });
        assert!(on_runner(&r, &rcaps()).is_err());
    }

    /// [D] A job runs an image by ID only when the image's label names the artifact's key.
    #[test]
    fn a_mismatched_label_is_refused() {
        let mut r = runner_req(&["ls"]);
        r.keys = None;
        for label in [None, Some("f".repeat(64))] {
            r.image = ImageRef::Id {
                id: IMG_ID.into(),
                key: key(),
                label,
            };
            let e = on_runner(&r, &rcaps()).unwrap_err();
            assert!(e.message.contains("label"), "{e:?}");
        }
        r.image = ImageRef::Id {
            id: IMG_ID.into(),
            key: key(),
            label: Some(KEY.into()),
        };
        let a = on_runner(&r, &rcaps()).unwrap();
        assert!(a.iter().any(|s| s == IMG_ID), "{a:?}");
    }

    /// [D] A networked build is refused unless the runner allows `build-net` for the project; `--pull=never` always.
    #[test]
    fn build_net_for_another_project_is_refused() {
        let b = |net| BuildReq {
            key: key(),
            containerfile: "/w/Containerfile".into(),
            context: "/w".into(),
            cache: "/r/jobs/x/dnf".into(),
            iidfile: "/r/jobs/x/image.id".into(),
            net,
            proxy: None,
            from: None,
        };
        let plain = RunnerArgs::runner("drgnx-run", "hub1", "s.slice");
        assert!(
            build_argv(&b(true), &plain).is_err(),
            "no opt-in for this project"
        );
        let a = strs(build_argv(&b(false), &plain).unwrap());
        assert!(
            a.contains(&"--pull=never".to_string()) && a.contains(&"--network=none".to_string()),
            "{a:?}"
        );
        assert!(
            a.iter().any(|s| s == &format!("org.drgnx.artifact={KEY}")),
            "{a:?}"
        );
        let mut allowed = plain;
        allowed.allowed = vec![Feature::BuildNet];
        let a = strs(build_argv(&b(true), &allowed).unwrap());
        assert!(!a.contains(&"--network=none".to_string()), "{a:?}");
    }

    /// [D] An image build sees the runner's package cache at the one path the recipe's scripts read.
    #[test]
    fn an_image_build_mounts_the_runners_package_cache_where_the_recipe_reads_it() {
        let b = BuildReq {
            key: key(),
            containerfile: "/w/Containerfile".into(),
            context: "/w".into(),
            cache: "/r/cache/p/private/gate/image-build".into(),
            iidfile: "/r/jobs/x/image.id".into(),
            net: false,
            proxy: None,
            from: None,
        };
        let a = strs(build_argv(&b, &RunnerArgs::runner("drgnx-run", "hub1", "s.slice")).unwrap());
        assert!(
            a.iter()
                .any(|s| s == "/r/cache/p/private/gate/image-build:/var/cache/drgnx-build:z"),
            "{a:?}"
        );
    }

    /// [D] (placement spec §11 M2): the base input made present here (pulled, or copied without its repository digest)
    /// is the build's `--from`, by image ID; an ID that is not one is refused.
    #[test]
    fn a_base_input_is_the_builds_from() {
        let mut b = BuildReq {
            key: key(),
            containerfile: "/w/Containerfile".into(),
            context: "/w".into(),
            cache: "/r/c".into(),
            iidfile: "/r/jobs/x/image.id".into(),
            net: false,
            proxy: None,
            from: Some(IMG_ID.into()),
        };
        let ra = RunnerArgs::runner("drgnx-run", "hub1", "s.slice");
        let a = strs(build_argv(&b, &ra).unwrap());
        assert!(a.contains(&format!("--from={IMG_ID}")), "{a:?}");
        b.from = Some("--privileged".into());
        assert!(build_argv(&b, &ra).is_err());
    }

    /// [D] A pull is by digest only.
    #[test]
    fn a_pull_is_by_digest_only() {
        assert!(pull_argv("registry.example/x:latest").is_err());
        assert!(pull_argv(&format!("registry.example/x@sha256:{}", "a".repeat(64))).is_ok());
        assert!(pull_argv("-x@sha256:aa").is_err());
    }

    /// [D] `ptrace` maps to the one capability.
    #[test]
    fn ptrace_adds_only_the_ptrace_capability() {
        let mut r = runner_req(&["ls"]);
        r.keys = None;
        r.features = vec![Feature::Ptrace];
        // not allowed for the project here: refused
        assert!(on_runner(&r, &rcaps()).is_err());
        let mut ra = RunnerArgs::runner("drgnx-run", "hub1", "drgnx-runner-work-x1a.slice");
        ra.allowed = vec![Feature::Ptrace];
        let a = strs(argv(&r, &rcaps(), &ra).unwrap());
        assert!(a.iter().any(|s| s == "--cap-add=SYS_PTRACE"), "{a:?}");
        assert!(
            !a.iter()
                .any(|s| s.contains("privileged") || s.contains("seccomp=unconfined"))
        );
        assert_eq!(Feature::parse("ptrace"), Some(Feature::Ptrace));
        let r = ContainerReq {
            features: vec![],
            ..r
        };
        assert!(
            !on_runner(&r, &rcaps())
                .unwrap()
                .iter()
                .any(|s| s.contains("PTRACE"))
        );
    }

    /// [D] A stage that declares no outputs gets no build folder: no output mount, no variable for one.
    #[test]
    fn a_stage_without_outputs_mounts_no_build_folder() {
        let r = with_runner(|m| m.outputs.clear());
        let a = on_runner(&r, &rcaps()).unwrap();
        let mounts: Vec<&String> = a
            .windows(2)
            .filter(|w| w[0] == "-v")
            .map(|w| &w[1])
            .collect();
        assert!(
            !mounts
                .iter()
                .any(|m| m.contains(":/target") || m.contains(":/outputs")),
            "{mounts:?}"
        );
        assert!(!a.iter().any(|s| s.contains("TARGET_DIR")), "{a:?}");
    }

    /// [D] The builder names no tool: a `plain` stage's argv holds no tool variable (the preset's `env` is where a
    /// tool's variable comes from, and only a stage that names the preset gets it), whatever outputs it mounts.
    #[test]
    fn no_tool_env_in_any_argv_without_a_preset() {
        let r = with_runner(|m| {
            m.outputs = vec![
                OutputMount {
                    layer: None,
                    host: "/r/o/one".into(),
                    inside: "/outputs/one".into(),
                },
                OutputMount {
                    layer: None,
                    host: "/r/o/two".into(),
                    inside: "/work/two".into(),
                },
            ]
        });
        let a = on_runner(&r, &rcaps()).unwrap();
        assert!(!a.iter().any(|s| s.contains("CARGO_")), "{a:?}");
        let mounts: Vec<&String> = a
            .windows(2)
            .filter(|w| w[0] == "-v")
            .map(|w| &w[1])
            .collect();
        assert!(mounts.iter().any(|m| *m == "/r/o/one:/outputs/one:rw,Z"));
        assert!(mounts.iter().any(|m| *m == "/r/o/two:/work/two:rw,Z"));
        // an output may not shadow our sockets or climb out
        for inside in [
            "/run/drgnx",
            "/etc",
            "/a/../work",
            "outputs/x",
            "/outputs:x",
        ] {
            let r = with_runner(|m| {
                m.outputs = vec![OutputMount {
                    layer: None,
                    host: "/r/o/one".into(),
                    inside: inside.into(),
                }]
            });
            assert!(on_runner(&r, &rcaps()).is_err(), "{inside}");
        }
    }

    /// [D] A job's variables are plain names of its own: the argv builder's and drgnx's are refused, and no `DRGNX_`
    /// name is ever written by the builder itself.
    #[test]
    fn no_drgnx_env_name_in_the_argv_builder() {
        let r = with_runner(|m| m.env = vec![("RUSTFLAGS".into(), "-Dwarnings".into())]);
        let a = on_runner(&r, &rcaps()).unwrap();
        assert!(a.iter().any(|s| s == "RUSTFLAGS=-Dwarnings"), "{a:?}");
        for bad in ["DRGNX_X", "MAKEFLAGS", "A B", "1A", ""] {
            let r = with_runner(|m| m.env = vec![(bad.into(), "v".into())]);
            assert!(on_runner(&r, &rcaps()).is_err(), "{bad:?}");
        }
        let r = with_runner(|m| m.env = vec![("OK".into(), "a\nb".into())]);
        assert!(on_runner(&r, &rcaps()).is_err(), "a newline in a value");
        let src = include_str!("podman.rs");
        let body = src.split("#[cfg(test)]").next().unwrap();
        let writes_drgnx = body
            .lines()
            .any(|l| l.contains("\"-e\"") && l.contains("DRGNX_"));
        assert!(!writes_drgnx);
    }

    /// [D] The gate's partition of a cache is mounted read-only beside the author's own, and the consts agree with the
    /// artifact module's.
    #[test]
    fn the_gate_cache_is_read_only_and_the_consts_agree() {
        let r = with_runner(|m| {
            m.caches = vec![CacheMount {
                host: "/r/cache/p/public/author/cargo".into(),
                inside: "/cache/cargo".into(),
                gate_ro: Some(("/r/cache/p/public/gate/cargo".into(), "cargo".into())),
            }]
        });
        let a = on_runner(&r, &rcaps()).unwrap();
        assert!(
            a.iter()
                .any(|s| s == "/r/cache/p/public/gate/cargo:/cache-gate/cargo:ro,z"),
            "{a:?}"
        );
        assert_eq!(OUT_INSIDE, crate::artifact::OUT_INSIDE);
        assert!(ART_INSIDE.starts_with('/') && GATE_CACHE_INSIDE.starts_with('/'));
    }

    /// [D] The folder of a cache's stats output (`cachestats::INSIDE`, which the runner itself mounts after a stage's own
    /// outputs) is an output path the argv builder takes: the switch proof run of 2026-12-11 had every stage with a
    /// `stats` command end `infra: setup` on it.
    #[test]
    fn the_stats_folder_is_an_output_the_runner_takes() {
        let r = with_runner(|m| {
            m.outputs.push(OutputMount {
                layer: None,
                host: "/r/attempt/cache-stats".into(),
                inside: super::super::cachestats::INSIDE.into(),
            })
        });
        let a = on_runner(&r, &rcaps()).unwrap_or_else(|e| panic!("{}", e.message));
        assert!(
            a.iter()
                .any(|s| s == "/r/attempt/cache-stats:/drgnx-stats:rw,Z"),
            "{a:?}"
        );
    }

    /// [D] An attempt that can't start because of what its job's spec asked for (an output, a cache or a variable of
    /// its pack the builder refuses) ends `infra: pack`, which no strike counts; one the runner's own state caused (no
    /// render node here) ends `infra: setup`, the runner's strike.
    #[test]
    fn a_refusal_the_job_caused_is_infra_pack_and_the_runners_is_infra_setup() {
        use forseti::classify::{cant_start, infra};
        let job_caused = [
            with_runner(|m| {
                m.outputs = vec![OutputMount {
                    layer: None,
                    host: "/r/o/one".into(),
                    inside: "/etc".into(),
                }]
            }),
            with_runner(|m| {
                m.caches = vec![CacheMount {
                    host: "/r/c".into(),
                    inside: "/tmp".into(),
                    gate_ro: None,
                }]
            }),
            with_runner(|m| m.env = vec![("DRGNX_X".into(), "v".into())]),
            runner_req(&[]),
        ];
        for r in job_caused {
            let e = on_runner(&r, &rcaps()).expect_err("refused").into_error();
            assert_eq!(cant_start(&e), infra::PACK, "{e}");
        }
        let mut no_node = runner_req(&["true"]);
        no_node.features = vec![Feature::Render];
        let mut ra = RunnerArgs::runner("drgnx-run", "hub1", "drgnx-runner-work-x1a.slice");
        ra.allowed = vec![Feature::Render];
        ra.render_node = None;
        let e = argv(&no_node, &rcaps(), &ra)
            .expect_err("no render node")
            .into_error();
        assert_eq!(cant_start(&e), infra::SETUP, "{e}");
    }
}
