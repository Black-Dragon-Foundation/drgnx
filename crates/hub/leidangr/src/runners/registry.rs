//! The runner registry (docs/develop/hub.md, "Runners: the registry"): which machines run the hub's jobs, and how one
//! becomes a runner.
//!
//! A runner is a [`Record`] the hub keeps (in the graph as kind `runner`, written by the hub only: [`UrdrStore`]) and
//! a link in the queue ([`super::queue::Queue`]). [`Registry::add`] probes the host, refuses one that is the hub's own
//! machine or lacks the runner contract (every missing item with its fix), copies the bundle for its architecture,
//! pulls the images by digest, benches it, records it and connects it. [`Registry::remove`] stops our units and
//! containers there and deletes the runner's folder.
//!
//! Everything the hub does on a host before the runner is connected goes through [`Transport`] as one command on its
//! three sessions (`sh -c` with the script, its standard input and its exit code), so the user's own ssh config
//! applies and nothing is installed but the one folder.

use super::bundle;
use super::cloud::ca::pin::HostKey;
use super::hostkey;
use super::link;
use super::queue::{Queue, RemoteRunner};
use super::ssh_config;
use super::transport::{Channels, LinkError, Transport};
use super::{NAME_MAX, Remote, RunnerCfg};
use forseti::{Accept as FAccept, ProjectId, RunnerTrust};
use hofr::{Frame, FrameWriter, PROTO_VERSION};
use jord::linux::podman::Feature;
use runstav::methods::runners::{
    self as wire, Accept, AddParams, Effective, HostFacts, Missing, Probed, Role, Trust,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};

/// What a runner's units, containers and files are named after, unless the user says otherwise. Letters, digits and
/// inner dashes: a unit's and a slice's name hold it.
pub const DEFAULT_PREFIX: &str = "drgnx";
/// The runner's one folder, under the user's home there, unless the user says otherwise.
pub const DEFAULT_ROOT: &str = ".drgnx-runner";
/// A Mac runner's folder under the runner account's home: `.noindex` keeps Spotlight out of targets and caches.
pub const MAC_ROOT: &str = ".drgnx-runner.noindex";
/// The bundle folder (and Rust target) a Mac runner takes: Apple silicon only.
pub const MAC_BUNDLE: &str = "aarch64-apple-darwin";

/// What kind of host `runner add` was given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostOs {
    Linux,
    Macos,
}

/// HOST's kind from its `uname -m`, `uname -s` and (on a Mac) `sysctl.proc_translated`: the OS, the architecture the
/// record keeps, and the folder under the bundles its bundle is in. A Rosetta shell on Apple silicon says x86_64 and
/// translated 1; an Intel Mac, any other kernel or architecture is refused.
fn host_kind(
    host: &str,
    machine: &str,
    kernel: &str,
    translated: &str,
) -> Result<(HostOs, String, String), RegError> {
    match kernel {
        "Linux" => match machine {
            "x86_64" | "aarch64" => Ok((HostOs::Linux, machine.into(), machine.into())),
            other => Err(refused(format!(
                "no runner bundle for {other} (x86_64 or aarch64)"
            ))),
        },
        "Darwin" => match (machine, translated) {
            ("arm64", _) | ("x86_64", "1") => {
                Ok((HostOs::Macos, "aarch64".into(), MAC_BUNDLE.into()))
            }
            _ => Err(refused(format!(
                "{host} is an Intel Mac ({machine}): Mac runners are Apple silicon only"
            ))),
        },
        other => Err(refused(format!(
            "{host} runs {other}: runners are Linux machines (a systemd user manager and rootless podman) or Macs with Apple silicon (macOS)"
        ))),
    }
}

/// How long a short command on a runner may take.
const SHORT: Duration = Duration::from_secs(120);
/// How long a copy, a pull or a bench may take.
const LONG: Duration = Duration::from_secs(900);
/// How long `serve` may take to answer a `probe` (its contract tools may take 30 s each).
const PROBE: Duration = Duration::from_secs(150);
/// How often a runner whose bundle copy failed is given the hub's bundle again ([`Registry::retry_stale`]).
const STALE_RETRY: Duration = Duration::from_secs(600);

/// The marker the last line of a command's output carries: its exit code.
pub(super) const EXIT: &str = "drgnx-exit:";

/// Why a registry call did not do what it was asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegError {
    /// The user's to fix: a name taken, a host that lacks the contract, the hub's own machine, a job still running.
    Refused(String),
    /// The runner or the link failed.
    Failed(String),
}

impl std::fmt::Display for RegError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RegError::Refused(s) | RegError::Failed(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for RegError {}

fn refused(s: impl Into<String>) -> RegError {
    RegError::Refused(s.into())
}

fn failed(s: impl Into<String>) -> RegError {
    RegError::Failed(s.into())
}

/// A queue ask that failed: the queue's owner thread is gone or never answered.
fn owner(e: villa::Error) -> RegError {
    failed(e.message())
}

impl From<LinkError> for RegError {
    fn from(e: LinkError) -> RegError {
        match e {
            LinkError::Refused(_) => RegError::Refused(e.to_string()),
            e => RegError::Failed(e.to_string()),
        }
    }
}

/// A runner as the hub keeps it: its identity (the host, where its folder is, its bundle, the architecture and OS its
/// bundle is for, linger, which its link needs) and what the user set. What a probe reads of the machine (cores, memory,
/// free disk, podman, landlock, features) is the queue's alone ([`super::queue::RunnerFacts`]), read fresh for each row
/// (the runner faults of 2026-12-20: the record's copy from `add` was the list's stale free disk and its missing
/// `fs-matrix`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub name: String,
    pub host: String,
    pub trust: Trust,
    /// What the machine is for. The hub sends it to `serve` in the `machine` frame (with the machine's `jobs.sizing`
    /// keys): a change of it needs no restart. An SSH machine is `shared` unless the user says otherwise.
    pub role: Role,
    pub accept: Accept,
    pub root: String,
    pub prefix: String,
    /// The folder under `<root>/bin/` the hub copied the bundle to: a hash of its `sleipnir`.
    pub bundle: String,
    pub arch: String,
    pub os: String,
    pub linger: bool,
    /// The bench's speed at `add`.
    #[serde(default)]
    pub speed: Option<f64>,
    /// The image its health check's canary and its bench ran in, by digest.
    #[serde(default)]
    pub image: Option<String>,
    /// What the user allowed at `add` beyond a Mac's dedicated standard account (`--allow-own-account`,
    /// `--allow-admin`); `serve` gets them at every start.
    #[serde(default)]
    pub allow_own_account: bool,
    #[serde(default)]
    pub allow_admin: bool,
    /// The IO gate's limit, percent, when the user set one (`--io-pct`); `serve` gets it at every start.
    #[serde(default)]
    pub io_pct: Option<u64>,
    /// The timing island (`--island`, a CPU list); `serve` gets it at every start.
    #[serde(default)]
    pub island: Option<String>,
    /// The opt-in container features the user allowed on this runner, per project (`runner feature`): keyed
    /// (feature, project). `serve` gets them at every start; the queue offers them (see `queue::advertised`).
    #[serde(default)]
    pub enabled: BTreeSet<(Feature, ProjectId)>,
    /// The host keys the user confirmed at `add` (`algo base64` lines): the one store of the pin. The ssh config's
    /// `known_hosts` file is rendered from them; none means the user's own `known_hosts` decides.
    #[serde(default)]
    pub host_keys: Vec<String>,
    /// Who paused the runner and when (`runner pause`): no new job goes there and its health checks wait. None: not
    /// paused. The queue holds a copy, written in the turn that writes this ([`Registry::pause`]).
    #[serde(default)]
    pub paused: Option<Paused>,
    /// The user's battery pause (`--battery-ok off`): no job starts there on battery. Off unless the user sets it. The
    /// queue holds a copy, written in the turn that writes this. A record of an older hub says `local.battery_ok`, whose
    /// off was the default and no choice: it is not read.
    #[serde(default)]
    pub battery_pause: bool,
    /// This machine's switches (`runner switch`): only the record of `local` has others than the defaults.
    #[serde(default)]
    pub local: LocalSwitches,
}

#[cfg(test)]
mod budgeted;
mod connect;
#[cfg(test)]
mod install_gate;
mod pause;
mod redial;
mod reserve;
mod step;
mod store;
use connect::{RestartEnds, UpgradeEnds};
pub use pause::{LocalSwitches, Paused, local_record_in, seed_local};
pub use reserve::{Edit, Reserve, ReserveEdit, ReserveWriter, apply_reserve};
use reserve::{check_reserve, no_room};
pub use store::{MemStore, Store, UrdrStore};

/// What the registry needs from the hub.
pub struct Cfg {
    pub transport: Arc<dyn Transport>,
    pub store: Arc<dyn Store>,
    pub queue: Arc<Queue>,
    /// The hub's id at a runner's `hello`.
    pub hub_id: String,
    /// This machine's boot id: a runner with the same one is this machine.
    pub hub_boot_id: String,
    /// The hub's `$XDG_RUNTIME_DIR`, where the generated ssh configs are (`ssh -G` reads one).
    pub runtime_dir: PathBuf,
    /// The built bundles: `<arch>/sleipnir` (and the other files of the list in `runners::bundle`), as `xtask/runner-bundle.sh` leaves them.
    pub bundles: PathBuf,
    /// Why those bundles are not this hub's own build (the install's manifest names another commit or runner protocol):
    /// no runner is given them, and the runner's row says it. None: the bundle is the hub's own, or a development build.
    pub bundle_foreign: Option<String>,
    /// The images a new runner pulls, by digest (`name@sha256:...`); the first benches it and runs its canary.
    pub images: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    /// The toolchains a Mac runner installs at `add` and `check` (every project's `runners.mac-toolchains`).
    pub toolchains: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
}

/// The hub's runners.
pub struct Registry {
    cfg: Cfg,
    /// One change at a time per runner: an `add`, `set`, `check`, dial or `remove` of a runner never interleaves with
    /// another change of the same runner, and never waits for a change of another one (audit M2: a dial of an
    /// unreachable host held a `pause` of every other runner). Each runs as a job of its runner's owner
    /// ([`Registry::turn`]), made at its first change; the map only grows with the names the hub has seen.
    turns: Mutex<BTreeMap<String, saman::ordered::Ordered>>,
    /// The hub's stop tree, from [`Registry::start`]: each runner's owner starts in it. Until then a change is refused.
    tree: std::sync::OnceLock<saman::tree::Tree>,
    /// Why a runner still runs an older bundle than the hub's: its last link's copy failed, and why (by name).
    stale: Mutex<BTreeMap<String, String>>,
    /// Where each runner's bundle copy stands while one runs (by name): written only by [`Registry::copy_bundle`],
    /// through [`CopyEnds`], which removes the entry however the copy ends (done, failed, or the call dropped).
    copying: Mutex<BTreeMap<String, Copying>>,
    /// The last close of a runner's link that did not see its sessions end, until an open works ([`Registry::opened`]).
    unclosed: Mutex<BTreeMap<String, step::Unclosed>>,
    /// Where a change of a machine's reserve goes: its `jobs.sizing` keys, the reserve's one owner. None: the registry
    /// refuses a change of it (a hub without settings).
    reserve_writer: Option<ReserveWriter>,
}

/// Where a bundle copy stands: the file it is copying (1-based) of all of them, and the bytes of the files already in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Copying {
    file: usize,
    files: usize,
    sent: u64,
    total: u64,
}

impl Copying {
    /// What the runner's row says of it, for example `copying the bundle (2 of 3, 41 MB of 120 MB)`.
    fn say(&self) -> String {
        format!(
            "copying the bundle ({} of {}, {} MB of {} MB)",
            self.file,
            self.files,
            self.sent / 1_000_000,
            self.total / 1_000_000
        )
    }
}

/// Ends runner NAME's copy state when its copy ends, however it ends.
struct CopyEnds<'a> {
    copying: &'a Mutex<BTreeMap<String, Copying>>,
    name: String,
}

impl Drop for CopyEnds<'_> {
    fn drop(&mut self) {
        saman::lock(self.copying).remove(&self.name);
    }
}

/// What a command printed, and how it ended.
struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

#[cfg(test)]
use bundle::{FILLER, test_version as bundle_version};

/// The folder under the hub's bundles RECORD's runner takes: its architecture, or the Mac bundle.
fn bundle_dir_of(rec: &Record) -> String {
    if rec.os.starts_with("macos") {
        MAC_BUNDLE.into()
    } else {
        rec.arch.clone()
    }
}

/// S in single quotes, for a shell on the runner.
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// SCRIPT as the remote shell runs it: its output, then its exit status after the marker (`parse_out`). The status is
/// SCRIPT's own, kept before the newline is printed (an `echo` in between would leave `$?` 0 for every script).
fn wrapped(script: &str) -> String {
    format!("( {script}\n); s=$?; echo; echo {EXIT}$s")
}

/// The output of a [`wrapped`] script: what it printed, and its exit status (-1 when unreadable); none without the marker.
fn parse_out(text: &str) -> Option<(String, i32)> {
    let at = text.rfind(EXIT)?;
    Some((
        text[..at].trim_end_matches('\n').trim_end().to_string(),
        text[at + EXIT.len()..].trim().parse::<i32>().unwrap_or(-1),
    ))
}

/// The tag a runner with PREFIX gives the image IMG it pulled by digest: `localhost/<prefix>-runner:<12 digits>`.
/// Pulled by digest alone an image is dangling, and any `podman image prune` takes it from under the runner;
/// `remove` takes the tag back (and so the image, unless something else holds it). IMG `@sha256:` gives the tag's
/// leading part, which every such tag starts with.
fn image_tag(prefix: &str, img: &str) -> String {
    let digest = img.rsplit("@sha256:").next().unwrap_or("");
    format!(
        "localhost/{}-runner:{}",
        prefix.to_ascii_lowercase(),
        digest.get(..12).unwrap_or(digest)
    )
}

/// The name the runner of P is added as: the one given, else its host's [`default_name`].
fn added_name(p: &AddParams) -> String {
    p.name
        .as_ref()
        .map(|n| n.as_str().to_string())
        .unwrap_or_else(|| default_name(p.host.as_str()))
}

/// The name a host gets when the user gives none: its first label, in the characters a name may have.
pub fn default_name(host: &str) -> String {
    let h = host.rsplit('@').next().unwrap_or(host);
    let label = h.split('.').next().unwrap_or(h);
    let name: String = label
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let name = name.trim_start_matches('-');
    let name = &name[..name.len().min(NAME_MAX)];
    if name.is_empty() {
        "runner".into()
    } else {
        name.into()
    }
}

/// What a refused host lacks, as one text: every item with its fix.
pub fn refusal_text(missing: &[Missing]) -> String {
    let mut s = String::from("this host doesn't meet the runner contract:");
    for m in missing {
        s.push_str(&format!("\n  - {}\n    fix: {}", m.what, m.fix));
    }
    s
}

fn forseti_trust(t: Trust) -> RunnerTrust {
    match t {
        Trust::Mine => RunnerTrust::Mine,
        Trust::MyCloud => RunnerTrust::MyCloud,
        Trust::Shared => RunnerTrust::Shared,
    }
}

fn forseti_accept(a: Accept) -> FAccept {
    match a {
        Accept::All => FAccept::All,
        Accept::Heavy => FAccept::Heavy,
    }
}

/// The role of a machine added with no role: a machine that drgnx starts in the user's cloud runs only jobs; any other
/// machine (the user's ssh machine, another person's) may have a person at it.
fn default_role(t: Trust) -> Role {
    match t {
        Trust::MyCloud => Role::Dedicated,
        Trust::Mine | Trust::Shared => Role::Shared,
    }
}

fn forseti_role(r: Role) -> forseti::MachineRole {
    match r {
        Role::Dedicated => forseti::MachineRole::Dedicated,
        Role::Shared => forseti::MachineRole::Shared,
    }
}

/// The command that runs `serve` for RECORD on its runner, before the flags of [`serve_flags`].
fn serve_command(r: &Record, hub_id: &str) -> Vec<String> {
    vec![
        format!("{}/bin/{}/sleipnir", r.root, r.bundle),
        "serve".into(),
        "--root".into(),
        r.root.clone(),
        "--prefix".into(),
        r.prefix.clone(),
        "--hub-id".into(),
        hub_id.to_string(),
        // the runner's name in its result rows is the record's, the one name the hub knows it by (without this, `serve`
        // names itself by its host name, and the hub takes its own runner's rows for a stranger's)
        "--name".into(),
        r.name.clone(),
    ]
}

/// `serve`'s flags for what the user allowed of RECORD's account, the IO limit and the timing island. The role and the
/// machine's `jobs.sizing` keys are no flags: the queue sends them in the `machine` frame ([`Queue::set_runner`]).
fn serve_flags(r: &Record) -> Vec<String> {
    let mut f: Vec<String> = [
        (r.allow_own_account, "--allow-own-account"),
        (r.allow_admin, "--allow-admin"),
    ]
    .into_iter()
    .filter(|(on, _)| *on)
    .map(|(_, flag)| flag.to_string())
    .collect();
    if let Some(n) = r.io_pct {
        f.extend(["--io-pct".to_string(), n.to_string()]);
    }
    if let Some(cpus) = &r.island {
        f.extend(["--island".to_string(), cpus.clone()]);
    }
    // a `mine` Linux runner's `kvm` is a probe fact offered to every project: its serve gets it for all (`*`); so is
    // `build-net`, whose consent is the hub's to check (the project's `build-net mine`, placement spec decision 2): the
    // hub sends an image build from the tree only where it is given, and the runner's own conf may still say off
    if r.trust == Trust::Mine && !r.os.starts_with("macos") {
        f.extend(["--feature".to_string(), "*:kvm".to_string()]);
        f.extend(["--feature".to_string(), "*:build-net".to_string()]);
    }
    for (feature, project) in &r.enabled {
        f.extend([
            "--feature".to_string(),
            format!("{project}:{}", feature.name()),
        ]);
    }
    f
}

/// The IO limit after `runners/set` GIVEN one: the new one, else the one kept.
fn io_pct_after(kept: Option<u64>, given: Option<u64>) -> Option<u64> {
    given.or(kept)
}

/// FEATURE switched ON or off for PROJECT in ENABLED. The names are the opt-ins a container job can ask for; a project key
/// is a plain word (it travels in a `--feature PROJECT:FEATURE` argument).
fn set_feature(
    enabled: &mut BTreeSet<(Feature, ProjectId)>,
    trust: Trust,
    project: &str,
    feature: &str,
    on: bool,
) -> Result<(), RegError> {
    let Some(feature) = Feature::parse(feature) else {
        return Err(refused(format!(
            "{feature:?} is not a runner feature: sandbox, udmabuf, render, kvm, build-net, ptrace or nested-containers"
        )));
    };
    if feature == Feature::Ptrace && on && trust != Trust::Mine {
        return Err(refused(
            "ptrace lets a job trace the processes of its container: it is allowed only on a `mine` runner, never on a shared or my-cloud one",
        ));
    }
    if feature == Feature::NestedContainers && on && trust != Trust::Mine {
        return Err(refused(
            "nested-containers makes a job root of its own user namespace, with the capabilities to run containers there: it is allowed only on a `mine` runner, never on a shared or my-cloud one",
        ));
    }
    if project.is_empty()
        || !project
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err(refused(format!(
            "{project:?} is not a project key: letters, digits, - _ ."
        )));
    }
    let entry = (feature, ProjectId(project.to_string()));
    if on {
        enabled.insert(entry);
    } else {
        enabled.remove(&entry);
    }
    Ok(())
}

/// What `serve`'s `hello-ok` and `probe-result` said.
struct Probe {
    boot_id: String,
    linger: bool,
    facts: Option<hofr::Facts>,
    missing: Vec<Missing>,
    limits: Option<String>,
    features: Vec<String>,
}

impl Registry {
    pub fn new(cfg: Cfg) -> Registry {
        if let Some(why) = &cfg.bundle_foreign {
            tracing::error!("runners: {why}: no runner gets this bundle");
        }
        Registry {
            cfg,
            turns: Mutex::default(),
            tree: std::sync::OnceLock::new(),
            stale: Mutex::default(),
            copying: Mutex::default(),
            unclosed: Mutex::default(),
            reserve_writer: None,
        }
    }

    /// The owner of the registry's changes started in TREE (the hub's stop tree), on the runtime the caller runs in. The
    /// hub's open of the registry does it before the registry serves a request; until then a change is refused.
    pub fn start(&self, tree: &saman::tree::Tree) {
        if self.tree.set(tree.clone()).is_ok() {
            for turns in saman::lock(&self.turns).values() {
                turns.start(tree);
            }
        }
        self.cfg.transport.start(tree);
    }
}

impl Drop for Registry {
    /// Only asks: each runner's owner of the changes ends by itself, and nothing waits for it here.
    fn drop(&mut self) {
        for turns in saman::lock(&self.turns).values() {
            turns.stop();
        }
    }
}

impl Registry {
    /// F as one change of runner NAME: after every change of NAME queued before it, and before the next; a change of
    /// another runner runs meanwhile. F gets the registry to work on. A change that was queued runs to its end when its
    /// caller is dropped; the owner's stop ends the ones still queued ([`RegError`] of the owner).
    async fn turn<T, Fut>(
        self: &Arc<Self>,
        name: &str,
        f: impl FnOnce(Arc<Registry>) -> Fut + Send + 'static,
    ) -> Result<T, RegError>
    where
        T: Send + 'static,
        Fut: std::future::Future<Output = Result<T, RegError>> + Send + 'static,
    {
        let turns = saman::lock(&self.turns)
            .entry(name.to_string())
            .or_insert_with(|| {
                let turns = saman::ordered::Ordered::new("runners-registry");
                // not started before the hub's start, nor after its stop: the change is refused
                if let Some(tree) = self.tree.get().filter(|t| !t.is_stopped()) {
                    turns.start(tree);
                }
                turns
            })
            .clone();
        let me = self.clone();
        // on the control plane in each step (prevention B): a blocking call in a turn is the plane's fault, the async
        // dial waits off the thread and passes
        turns
            .run(saman::plane::marked("runners-registry", async move {
                f(me).await
            }))
            .await
            .map_err(owner)?
    }

    fn base_cfg(&self, name: &str, host: &str) -> RunnerCfg {
        let idle = vec!["true".to_string()];
        RunnerCfg {
            name: name.into(),
            host: host.into(),
            linger: true,
            cloud: None,
            pinned: vec![],
            remote: Remote {
                control: idle.clone(),
                bulk_in: idle.clone(),
                bulk_out: idle,
            },
        }
    }

    /// [`Self::base_cfg`] for RECORD's runner, with the host keys its record holds.
    fn record_cfg(&self, r: &Record) -> RunnerCfg {
        let mut c = self.base_cfg(&r.name, &r.host);
        c.pinned = super::hostkey::parse(&r.host_keys.join("\n"));
        c
    }

    /// The config that runs `serve` for RECORD on the runner.
    async fn serve_cfg(&self, r: &Record) -> Result<RunnerCfg, RegError> {
        let mut c = self.record_cfg(r);
        c.linger = r.linger;
        c.remote.control = serve_command(r, &self.cfg.hub_id);
        c.remote.control.extend(serve_flags(r));
        // the sync channels are Task 20's; until then they hold the sessions open and carry nothing
        c.remote.bulk_in = vec!["cat".into()];
        c.remote.bulk_out = vec!["cat".into()];
        Ok(c)
    }

    /// SCRIPT on the runner CFG names, STDIN on its standard input, as one `sh -c` on the runner's control session.
    async fn sh(
        &self,
        cfg: &RunnerCfg,
        script: &str,
        stdin: &[u8],
        limit: Duration,
    ) -> Result<Out, RegError> {
        let mut c = cfg.clone();
        c.remote.control = vec!["sh".into(), "-c".into(), wrapped(script)];
        let channels = self.open_for(&c, script).await?;
        let Channels {
            control,
            bulk_in,
            bulk_out,
        } = channels;
        let _held = (bulk_in, bulk_out);
        let (mut tx, mut rx, err) = (control.tx, control.rx, control.err);
        let run = async {
            let write = async {
                annall::done(tx.write_all(stdin).await, "registry");
                // the drop ends the command's input: over ssh it is a pipe, whose `shutdown` closes nothing
                drop(tx);
            };
            let read = async {
                let mut out = Vec::new();
                annall::done(rx.read_to_end(&mut out).await, "registry");
                out
            };
            let read_err = async {
                let mut out = Vec::new();
                if let Some(mut e) = err {
                    annall::done(e.read_to_end(&mut out).await, "registry");
                }
                out
            };
            let ((), out, err) = tokio::join!(write, read, read_err);
            (out, err)
        };
        let (out, err) = crate::clock::timeout(limit, run).await.map_err(|_| {
            failed(format!(
                "{}: the command took over {} s",
                cfg.name,
                limit.as_secs()
            ))
        })?;
        let text = String::from_utf8_lossy(&out).into_owned();
        let stderr = String::from_utf8_lossy(&err).trim().to_string();
        let (body, code) = match parse_out(&text) {
            Some(v) => v,
            None => {
                return Err(failed(format!(
                    "{}: the command ended without an exit code: {stderr}",
                    cfg.name
                )));
            }
        };
        Ok(Out {
            code,
            stdout: body,
            stderr,
        })
    }

    /// Like [`Registry::sh`], and a command that fails is a [`RegError::Failed`] with what it said.
    async fn sh_ok(
        &self,
        cfg: &RunnerCfg,
        script: &str,
        stdin: &[u8],
        limit: Duration,
    ) -> Result<String, RegError> {
        let o = self.sh(cfg, script, stdin, limit).await?;
        if o.code == 0 {
            Ok(o.stdout)
        } else {
            Err(failed(format!(
                "{}: `{}` failed ({}): {}",
                cfg.name,
                script.lines().next().unwrap_or(""),
                o.code,
                if o.stderr.is_empty() {
                    &o.stdout
                } else {
                    &o.stderr
                }
            )))
        }
    }

    /// `serve` of RECORD's folder asked for its `hello-ok` and its `probe`, once, over one set of sessions that end
    /// when it returns.
    async fn probe_serve(&self, r: &Record) -> Result<Probe, RegError> {
        let cfg = self.serve_cfg(r).await?;
        let channels = self.open_for(&cfg, "sleipnir serve (probe)").await?;
        let Channels {
            control,
            bulk_in,
            bulk_out,
        } = channels;
        let (mut tx, rx) = (control.tx, control.rx);
        let mut w = FrameWriter::new(Vec::new());
        for f in [
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: self.cfg.hub_id.clone(),
            },
            Frame::Probe,
        ] {
            w.write(&f).map_err(|e| failed(e.to_string()))?;
        }
        tx.write_all(&w.into_inner())
            .await
            .map_err(|e| failed(format!("{}: {e}", cfg.name)))?;
        tx.flush()
            .await
            .map_err(|e| failed(format!("{}: {e}", cfg.name)))?;
        let mut rx = BufReader::new(rx);
        let name = cfg.name.clone();
        let read = async {
            let (mut hello, mut result) = (None, None);
            while hello.is_none() || result.is_none() {
                match link::read_frame(&mut rx).await {
                    Ok(Some(Frame::HelloOk {
                        boot_id,
                        linger,
                        missing,
                        ..
                    })) => hello = Some((boot_id, linger, missing)),
                    Ok(Some(Frame::ProbeResult {
                        facts,
                        missing,
                        limits,
                        features,
                        ..
                    })) => result = Some((facts, missing, limits, features)),
                    Ok(Some(_)) => {}
                    Ok(None) => {
                        return Err(failed(format!("{name}: serve ended before it answered")));
                    }
                    Err(e) => return Err(failed(format!("{name}: {e}"))),
                }
            }
            Ok((hello.expect("hello-ok"), result.expect("probe-result")))
        };
        let ping = self.cfg.queue.link_of(&cfg.name).sane().ping();
        let read = step::pinged(&mut tx, ping, read);
        let ((boot_id, linger, mut missing), (facts, more, limits, features)) =
            crate::clock::timeout(PROBE, read).await.map_err(|_| {
                failed(format!(
                    "{}: serve didn't answer in {} s",
                    cfg.name,
                    PROBE.as_secs()
                ))
            })??;
        // the next step opens three sessions of its own: these three are over first
        step::ended(&cfg.name, (tx, Box::new(rx)), [bulk_in, bulk_out]).await?;
        for m in more {
            if !missing.iter().any(|x| x.what == m.what) {
                missing.push(m);
            }
        }
        let missing = missing
            .into_iter()
            .map(|m| Missing {
                what: m.what,
                fix: m.fix,
            })
            .collect();
        Ok(Probe {
            boot_id,
            linger,
            facts,
            missing,
            limits,
            features,
        })
    }

    /// What applies to HOST's connection under the generated config (`ssh -G`), and what the host is: the facts of
    /// the runner contract, or everything it lacks. The host is not recorded; the bundle is put in its folder.
    ///
    /// A host whose key the user's `known_hosts` does not know answers its keys (`host_key` unconfirmed) and nothing
    /// more: nothing is read from a host that is not trusted. PIN, the fingerprints the user confirmed, lets it go on
    /// (networking design 9.2).
    pub async fn probe_host(
        self: &Arc<Self>,
        host: &str,
        pin: &[String],
    ) -> Result<Probed, RegError> {
        let name = format!("probe-{:.8}", hex(&Sha256::digest(host.as_bytes())));
        let mut rc = self.base_cfg(&name, host);
        rc.check().map_err(|e| refused(e.message()))?;
        let found = self.host_keys_of(&rc).await?;
        let keys = match hostkey::decide(host, &found, pin) {
            Ok(keys) => keys,
            Err(hostkey::KeyRefusal::Unconfirmed { presented, .. }) => {
                return Ok(Probed {
                    effective: Effective::default(),
                    facts: None,
                    missing: vec![],
                    host_key: Some(wire::HostKeyState::Unconfirmed),
                    host_keys: presented
                        .into_iter()
                        .map(|(algo, sha256)| wire::HostKeyFp { algo, sha256 })
                        .collect(),
                });
            }
            Err(refusal) => return Err(refused(refusal.to_string())),
        };
        let host_key = if keys.is_empty() {
            wire::HostKeyState::Known
        } else {
            wire::HostKeyState::Pinned
        };
        rc.pinned = keys.clone();
        let (dir, at, text) = (
            self.cfg.runtime_dir.clone(),
            name.clone(),
            ssh_config::render(&rc, &ssh_config::dir(&self.cfg.runtime_dir, &name)),
        );
        let config = crate::clock::blocking(move |b| ssh_config::write(b, &dir, &at, &text))
            .await
            .map_err(|e| failed(format!("writing the ssh config: {e}")))?
            .map_err(|e| failed(format!("writing the ssh config: {e}")))?;
        let effective = super::transport::effective(&config, host).await?;
        let effective = Effective {
            forward_agent: effective.forward_agent,
            forwards: effective.forwards,
            proxy: effective.proxy,
        };
        let (at, on) = (name.clone(), host.to_string());
        let staged = self
            .turn(&name, move |me| async move {
                let staged = me.stage(&at, &on, None, None, (false, false), &keys).await;
                me.cfg.transport.stop(&at).await;
                Ok(staged)
            })
            .await?;
        let (rec, probe) = staged?;
        let _only_when_used_elsewhere = &rec;
        Ok(match probe.facts {
            Some(f) if all_missing(&probe).is_empty() => Probed {
                effective,
                facts: Some(host_facts(&f)),
                missing: vec![],
                host_key: Some(host_key),
                host_keys: vec![],
            },
            _ => Probed {
                effective,
                facts: None,
                missing: all_missing(&probe),
                host_key: Some(host_key),
                host_keys: vec![],
            },
        })
    }

    /// The hub's `sleipnir` for a runner of BUNDLE_DIR (its architecture, or the Mac bundle) and ARCH, read; refused,
    /// with how to build it, when the hub has none.
    async fn hub_sleipnir(&self, bundle_dir: &str, arch: &str) -> Result<Vec<u8>, RegError> {
        if let Some(why) = &self.cfg.bundle_foreign {
            return Err(refused(why.clone()));
        }
        let mac = bundle_dir == MAC_BUNDLE;
        let file = self.cfg.bundles.join(bundle_dir).join("sleipnir");
        tokio::fs::read(&file).await.map_err(|_| {
            refused(if mac {
                format!(
                    "no runner bundle for {MAC_BUNDLE}: the hub has no {}. Build `sleipnir` on a Mac, from the hub's \
                     commit, and copy it there (docs/guide/runners.md, \"Add a Mac\")",
                    file.display()
                )
            } else {
                format!(
                    "no runner bundle for {arch}: {}",
                    bundle::build_hint(Some(arch))
                )
            })
        })
    }

    /// The hub's bundle for BUNDLE_DIR copied over CFG's sessions into `<ROOT>/bin/<version>/`, each file checked
    /// against its sum before it takes its name: the files are the list of `runners::bundle`, and the version (a hash of
    /// every one of them) is the folder's name.
    async fn copy_bundle(
        &self,
        cfg: &RunnerCfg,
        root: &str,
        bundle_dir: &str,
        arch: &str,
        mac: bool,
    ) -> Result<String, RegError> {
        let dir = self.cfg.bundles.join(bundle_dir);
        let sleipnir = self.hub_sleipnir(bundle_dir, arch).await?;
        // the files of the one list (`runners::bundle`; a Mac's is `sleipnir` alone: it takes no keyed jobs and no
        // containers), and the version they all give
        let loaded = bundle::load(&dir, arch, mac, sleipnir)
            .await
            .map_err(refused)?;
        let bundle = bundle::version_of(&loaded);
        // a Mac's root is the runner account's own, 0700, and its checksum tool is `shasum`
        let (sum, made) = if mac {
            (
                "shasum -a 256 -c -",
                format!("mkdir -p {r}; chmod 700 {r}; ", r = quote(root)),
            )
        } else {
            ("sha256sum -c -", String::new())
        };
        // the files the hub has, with their sizes: what the runner's row says of the copy while it runs
        let total: u64 = loaded.iter().map(|(_, b)| b.len() as u64).sum();
        let _ends = CopyEnds {
            copying: &self.copying,
            name: cfg.name.clone(),
        };
        let mut sent = 0;
        // how many tries one file gets in a row: `jobs.sizing.bundle-tries` of this machine as the settings say now
        let max_tries = self
            .cfg
            .queue
            .machine_settings(&cfg.name)
            .await
            .map_err(owner)?
            .bundle_tries;
        for (i, (file, bytes)) in loaded.iter().enumerate() {
            let (file, size) = (file.as_str(), bytes.len() as u64);
            saman::lock(&self.copying).insert(
                cfg.name.clone(),
                Copying {
                    file: i + 1,
                    files: loaded.len(),
                    sent,
                    total,
                },
            );
            let d = quote(&format!("{root}/bin/{bundle}"));
            // a few tries in a row, each from where the last one stopped (a lost link, a closed session); a refused
            // open is the link's own answer and ends the copy at once
            let mut tries = 0;
            loop {
                tries += 1;
                match self.send_file(cfg, &d, &made, sum, file, bytes).await {
                    Ok(()) => break,
                    Err(e @ RegError::Refused(_)) => return Err(e),
                    Err(e) if tries >= max_tries => return Err(e),
                    Err(e) => tracing::info!(
                        "runners: {}: the copy of {file} stopped ({e}); it goes on from its part",
                        cfg.name
                    ),
                }
            }
            sent += size;
        }
        Ok(bundle)
    }

    /// FILE's BYTES into the folder D (quoted; MADE makes the root first) on the runner CFG names, resumed: the runner
    /// says how much of `FILE.part` it holds, only the rest is sent and appended, and the whole part is checked against
    /// the sum (SUM is the checking command) before it takes its name. A part that fails the check is removed, so the
    /// next try starts from nothing.
    async fn send_file(
        &self,
        cfg: &RunnerCfg,
        d: &str,
        made: &str,
        sum: &str,
        file: &str,
        bytes: &[u8],
    ) -> Result<(), RegError> {
        let have = self
            .sh_ok(
                cfg,
                &format!(
                    "f={d}/{file}.part; if [ -f \"$f\" ]; then wc -c < \"$f\"; else echo 0; fi"
                ),
                &[],
                SHORT,
            )
            .await?;
        // a part longer than the file is no part of it
        let from = have
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|n| *n <= bytes.len())
            .unwrap_or(0);
        let start = if from == 0 { ": > \"$f\"; " } else { "" };
        let sha = hex(&Sha256::digest(bytes));
        let script = format!(
            "set -e; {made}d={d}; mkdir -p \"$d\"; f=\"$d/{file}.part\"; {start}head -c {rest} >> \"$f\"; \
             if echo '{sha}  '\"$f\" | {sum} >/dev/null; then chmod 755 \"$f\"; mv \"$f\" \"$d/{file}\"; \
             else rm -f \"$f\"; echo 'the copy of {file} does not match its sum' >&2; exit 1; fi",
            rest = bytes.len() - from
        );
        // exactly REST bytes are read, so the copy never waits for the end of the input
        self.sh_ok(cfg, &script, &bytes[from..], LONG).await?;
        Ok(())
    }

    /// RECORD with the hub's own bundle, when it runs another: copied to the runner and recorded (its features, profile
    /// and the rest kept). None: it runs the hub's bundle already, or the hub has none for it. An error: the copy
    /// failed, and the runner keeps the bundle it has.
    async fn upgrade_bundle(&self, rec: &Record) -> Result<Option<Record>, RegError> {
        // a bundle of another build is copied to no runner: the row says so, and `ratatoskr update` is the fix
        if let Some(why) = &self.cfg.bundle_foreign {
            return Err(failed(why.clone()));
        }
        let dir = bundle_dir_of(rec);
        let Ok(sleipnir) = tokio::fs::read(self.cfg.bundles.join(&dir).join("sleipnir")).await
        else {
            return Ok(None);
        };
        let loaded = bundle::load(
            &self.cfg.bundles.join(&dir),
            &rec.arch,
            dir == MAC_BUNDLE,
            sleipnir,
        )
        .await
        .map_err(failed)?;
        if bundle::version_of(&loaded) == rec.bundle {
            return Ok(None);
        }
        let cfg = self.record_cfg(rec);
        let bundle = self
            .copy_bundle(&cfg, &rec.root, &dir, &rec.arch, dir == MAC_BUNDLE)
            .await?;
        let mut new = rec.clone();
        new.bundle = bundle;
        self.cfg.store.put(&new).await.map_err(failed)?;
        // a new bundle has passed no check: no job goes there until its canary passes
        self.cfg
            .queue
            .set_unproven(&rec.name)
            .await
            .map_err(owner)?;
        Ok(Some(new))
    }

    /// Where NAME's bundle copy stands, as its row says it (none: no copy runs).
    fn copy_state(&self, name: &str) -> Option<String> {
        saman::lock(&self.copying).get(name).map(Copying::say)
    }

    /// Why NAME runs an older bundle than the hub's, for its row (none: it runs the hub's).
    fn stale_bundle(&self, name: &str) -> Option<String> {
        saman::lock(&self.stale).get(name).cloned()
    }

    /// Each runner whose last bundle copy failed (its row's stale mark) given the hub's bundle again, one at a time: the
    /// copy resumes from its parts, and a runner it reached is linked again from the new bundle (placement spec §11 M8).
    /// [`Registry::redial_lost`] runs it every [`STALE_RETRY`]; `runner upgrade` stays the override.
    pub async fn retry_stale(self: &Arc<Self>) {
        let names: Vec<String> = saman::lock(&self.stale).keys().cloned().collect();
        for name in names {
            let at = name.clone();
            let turn = self
                .turn(&name, move |me| async move {
                    // another change (an upgrade, a remove) may have ended the mark meanwhile
                    if me.stale_bundle(&at).is_none() {
                        return Ok(());
                    }
                    let Ok(rec) = me.record(&at).await else {
                        return Ok(());
                    };
                    // `connect` copies the bundle (a failure keeps the mark and the old bundle) and links it again
                    match me.connect(&rec).await {
                        Ok(_) => tracing::info!("runners: {at}: the hub's bundle was given again"),
                        Err(e) => {
                            tracing::info!(
                                "runners: {at}: the bundle copy is tried again later: {e}"
                            )
                        }
                    }
                    Ok(())
                })
                .await;
            if let Err(e) = turn {
                tracing::info!("runners: {name}: the bundle copy was not tried: {e}");
            }
        }
    }

    /// NAME given the hub's bundle now. It drains first: no new job goes there, and the upgrade waits for its jobs to
    /// end, at most [`forseti::drain::DRAIN_ABANDON_S`] (the whole-machine drain's limit); past it the upgrade is refused
    /// naming the attempts still running, and the runner keeps its bundle and takes jobs again (never half swapped).
    /// Drained, the bundle is copied and recorded, `serve` linked again from it, and the runner is unproven until its
    /// canary passes. A failed copy is the answer's error, and the runner keeps the bundle it has (and is linked again
    /// from it). The call dropped, the upgrade runs to its end (the drain ends with it).
    pub async fn upgrade(self: &Arc<Self>, name: &str) -> Result<wire::Runner, RegError> {
        let name = name.to_string();
        self.turn(
            &name.clone(),
            move |me| async move { me.upgraded(&name).await },
        )
        .await
    }

    async fn upgraded(&self, name: &str) -> Result<wire::Runner, RegError> {
        let rec = self.record(name).await?;
        let drain = UpgradeEnds {
            q: &self.cfg.queue,
            name,
        };
        let answer = self.cfg.queue.upgrade_drain(name).await.map_err(owner)?;
        match answer.await {
            Ok(Ok(())) => {}
            Ok(Err(left)) => {
                return Err(refused(format!(
                    "{name}: attempts still running: {}; its bundle is kept",
                    left.join(", ")
                )));
            }
            Err(_) => return Err(failed(format!("{name}: the queue ended its drain"))),
        }
        let linked = self.connect(&rec).await?;
        // the swap is done: the drain ends before the row is read, so it says the new bundle's state
        drop(drain);
        if let Some(why) = self.stale_bundle(name) {
            return Err(failed(format!("{name}: {why}")));
        }
        self.view(&linked).await
    }

    /// The host's architecture and home, the bundle copied into `<root>/bin/<version>/`, and `serve`'s probe of it:
    /// a record with the facts filled in and no user choices (trust, profile) beyond the defaults and what the user
    /// allowed of the account (OWN_ACCOUNT, ADMIN: `serve`'s contract reads them).
    async fn stage(
        &self,
        name: &str,
        host: &str,
        root: Option<&str>,
        prefix: Option<&str>,
        (own_account, admin): (bool, bool),
        keys: &[HostKey],
    ) -> Result<(Record, Probe), RegError> {
        let mut cfg = self.base_cfg(name, host);
        cfg.pinned = keys.to_vec();
        cfg.check().map_err(|e| refused(e.message()))?;
        // a Rosetta shell reports x86_64 on Apple silicon: `sysctl.proc_translated` says so
        let basics = self
            .sh_ok(
                &cfg,
                "uname -m; uname -s; printf '%s\\n' \"$HOME\"; \
                 if [ \"$(uname -s)\" = Darwin ]; then sysctl -n sysctl.proc_translated 2>/dev/null; fi; true",
                &[],
                SHORT,
            )
            .await?;
        let mut lines = basics.lines();
        let (machine, kernel, home, translated) = (
            lines.next().unwrap_or("").trim().to_string(),
            lines.next().unwrap_or("").trim().to_string(),
            lines.next().unwrap_or("").trim().to_string(),
            lines.next().unwrap_or("").trim().to_string(),
        );
        let (os, arch, bundle_dir) = host_kind(host, &machine, &kernel, &translated)?;
        let mac = os == HostOs::Macos;
        let root = match root {
            Some(r) => r.to_string(),
            None if mac => format!("{home}/{MAC_ROOT}"),
            None => format!("{home}/{DEFAULT_ROOT}"),
        };
        check_root(&root, &home)?;
        let prefix = prefix.unwrap_or(DEFAULT_PREFIX).to_string();
        let bundle = self
            .copy_bundle(&cfg, &root, &bundle_dir, &arch, mac)
            .await?;
        if mac {
            // targets and caches are not backed up (the user's own setting decides nothing else); a Mac without Time
            // Machine set up still takes the exclusion
            let tm = format!(
                "tmutil addexclusion {} >/dev/null 2>&1 || echo 'tmutil addexclusion failed' >&2",
                quote(&root)
            );
            self.sh_ok(&cfg, &tm, &[], SHORT).await?;
            self.mac_toolchains(&cfg, &root, &bundle).await;
        }
        let mut rec = Record {
            name: name.into(),
            host: host.into(),
            trust: Trust::Mine,
            role: Role::Shared,
            accept: Accept::All,
            root,
            prefix,
            bundle,
            arch,
            os: String::new(),
            linger: true,
            speed: None,
            image: None,
            allow_own_account: own_account,
            allow_admin: admin,
            io_pct: None,
            island: None,
            enabled: BTreeSet::new(),
            host_keys: keys
                .iter()
                .map(|k| format!("{} {}", k.algo, super::cloud::b64(&k.blob)))
                .collect(),
            paused: None,
            battery_pause: false,
            local: LocalSwitches::default(),
        };
        let probe = self.probe_serve(&rec).await?;
        rec.linger = probe.linger;
        // the OS family names its bundle; the machine's other facts go to the queue with the link ([`Self::finish_add`])
        if let Some(f) = &probe.facts {
            rec.os = f.os.clone();
        }
        Ok((rec, probe))
    }

    /// A Mac's toolchains: every project's pins installed into ROOT by `sleipnir tools` (the user's `mise`), as the
    /// runner account and outside any job, before the probe reads them as `tool:` features. Nothing here refuses: a pin
    /// that failed is logged and its jobs wait with the reason, and a Mac without `mise` fails the contract.
    async fn mac_toolchains(&self, cfg: &RunnerCfg, root: &str, bundle: &str) {
        let pins = (self.cfg.toolchains)();
        if pins.is_empty() {
            return;
        }
        let script = format!(
            "{}/bin/{}/sleipnir tools --root {} {}",
            quote(root),
            quote(bundle),
            quote(root),
            pins.iter().map(|p| quote(p)).collect::<Vec<_>>().join(" ")
        );
        match self.sh_ok(cfg, &script, &[], LONG).await {
            Ok(out) => {
                let last = out.lines().rev().find(|l| l.trim_start().starts_with('{'));
                let v: serde_json::Value =
                    serde_json::from_str(last.unwrap_or("")).unwrap_or_default();
                for o in v["outcomes"].as_array().into_iter().flatten() {
                    if let Some(why) = o["failed"].as_str() {
                        tracing::warn!("runners: {}: {} not installed: {why}", cfg.name, o["pin"]);
                    }
                }
            }
            Err(e) => tracing::warn!("runners: {}: the toolchains: {e:?}", cfg.name),
        }
    }

    /// A host made a runner: the probe and the contract, the bundle, the images pulled by digest, a bench, the record,
    /// the link.
    pub async fn add(self: &Arc<Self>, p: AddParams) -> Result<wire::Runner, RegError> {
        // the new name's turn: a second add of the same name waits for this one and finds it recorded
        let name = added_name(&p);
        self.turn(&name, move |me| async move { me.added(p).await })
            .await
    }

    async fn added(&self, p: AddParams) -> Result<wire::Runner, RegError> {
        let host = p.host.as_str().to_string();
        let name = added_name(&p);
        self.base_cfg(&name, &host)
            .check()
            .map_err(|e| refused(e.message()))?;
        check_reserve(Reserve {
            mib: p.reserve_mib,
            threads: p.reserve_threads,
            away_mib: p.away_reserve_mib,
            dedicated_mib: p.dedicated_reserve_mib,
            dedicated_threads: p.dedicated_reserve_threads,
        })?;
        let known = self.cfg.store.list().await.map_err(failed)?;
        if known.iter().any(|r| r.name == name) {
            return Err(refused(format!("{name} is a runner already")));
        }
        // the host key first (networking design 9.2): the hub never trusts an unknown one by itself and never asks; the
        // keys the user confirmed go into the record
        let found = self.host_keys_of(&self.base_cfg(&name, &host)).await?;
        let pin: Vec<String> = p.pin.iter().map(|s| s.as_str().to_string()).collect();
        let keys = hostkey::decide(&host, &found, &pin).map_err(|r| refused(r.to_string()))?;
        let staged = self
            .stage(
                &name,
                &host,
                p.root.as_ref().map(|r| r.as_str()),
                p.prefix.as_ref().map(|r| r.as_str()),
                (p.allow_own_account, p.allow_admin),
                &keys,
            )
            .await;
        let (mut rec, probe) = match staged {
            Ok(x) => x,
            Err(e) => {
                self.cfg.transport.stop(&name).await;
                return Err(e);
            }
        };
        let done = self.finish_add(&mut rec, &probe, &p).await;
        if done.is_err() {
            self.cfg.transport.stop(&name).await;
        }
        done?;
        self.view(&rec).await
    }

    async fn finish_add(
        &self,
        rec: &mut Record,
        probe: &Probe,
        p: &AddParams,
    ) -> Result<(), RegError> {
        if !self.cfg.hub_boot_id.is_empty() && probe.boot_id == self.cfg.hub_boot_id {
            return Err(refused(
                "this is the hub's own machine; it already runs jobs as `local`",
            ));
        }
        if !all_missing(probe).is_empty() {
            return Err(refused(refusal_text(&all_missing(probe))));
        }
        rec.trust = p.trust;
        rec.role = p.role.unwrap_or_else(|| default_role(p.trust));
        rec.io_pct = p.io_pct;
        rec.accept = p.accept.unwrap_or(Accept::All);
        let cfg = self.record_cfg(rec);
        let images = (self.cfg.images)();
        for img in &images {
            if !img.contains("@sha256:")
                || img
                    .chars()
                    .any(|c| c.is_whitespace() || c.is_control() || c == '\'')
            {
                return Err(refused(format!(
                    "the image {img:?} is not pinned by digest (name@sha256:...)"
                )));
            }
            self.sh_ok(
                &cfg,
                &format!(
                    "{{ podman image exists {img} || podman pull --quiet {img}; }} && podman tag {img} {tag}",
                    img = quote(img),
                    tag = quote(&image_tag(&rec.prefix, img)),
                ),
                &[],
                LONG,
            )
            .await?;
        }
        if let Some(img) = images.first() {
            rec.image = Some(img.clone());
            rec.speed = Some(self.bench_run(rec, img).await?);
        }
        self.cfg.store.put(rec).await.map_err(failed)?;
        // the reserve is the machine's setting: the flags write it once the record is kept, before the first start reads
        // it; what a later refusal drops with the record, it takes back
        let reserve = ReserveEdit {
            mib: Edit::set_or_keep(p.reserve_mib),
            threads: Edit::set_or_keep(p.reserve_threads),
            away_mib: Edit::set_or_keep(p.away_reserve_mib),
            dedicated_mib: Edit::set_or_keep(p.dedicated_reserve_mib),
            dedicated_threads: Edit::set_or_keep(p.dedicated_reserve_threads),
        };
        if let Err(e) = self.write_reserve(&rec.name, reserve).await {
            annall::done(self.cfg.store.remove(&rec.name).await, "registry");
            return Err(e);
        }
        // its bundle has passed no health check: no job goes there until its canary, due at its link, passes
        if let Err(e) = self.cfg.queue.set_unproven(&rec.name).await.map_err(owner) {
            self.take_back(&rec.name, reserve).await;
            return Err(e);
        }
        if let Err(e) = self.connect(rec).await {
            self.take_back(&rec.name, reserve).await;
            return Err(e);
        }
        // the add's probe is the runner's first: the queue takes it as it takes a link's `probe-result`
        self.cfg
            .queue
            .take_probe(&rec.name, probe.facts.clone(), probe.features.clone())
            .await
            .map_err(owner)?;
        Ok(())
    }

    /// What a failed add takes back once its record is kept and its reserve written: the record, the health the queue
    /// began for it, and the reserve it set (a failure in the middle leaves no half-added runner).
    async fn take_back(&self, name: &str, reserve: ReserveEdit) {
        annall::done(self.cfg.store.remove(name).await, "registry");
        annall::done(self.cfg.queue.forget_health(name).await, "registry");
        annall::done(self.write_reserve(name, reserve.undo()).await, "registry");
    }

    /// The reference workload under the runner's caps, in IMG: its speed.
    async fn bench_run(&self, rec: &Record, img: &str) -> Result<f64, RegError> {
        let cfg = self.record_cfg(rec);
        let script = format!(
            "{}/bin/{}/sleipnir bench --root {} --image {}",
            quote(&rec.root),
            quote(&rec.bundle),
            quote(&rec.root),
            quote(img)
        );
        let out = self.sh_ok(&cfg, &script, &[], LONG).await?;
        let line = out.lines().rev().find(|l| l.trim_start().starts_with('{'));
        let result: serde_json::Value = serde_json::from_str(line.unwrap_or(""))
            .map_err(|e| failed(format!("{}: the bench's answer isn't JSON: {e}", rec.name)))?;
        result["speed"]
            .as_f64()
            .ok_or_else(|| failed(format!("{}: the bench's answer has no speed", rec.name)))
    }

    /// RECORD's runner linked into the queue: `serve` started over the transport, its session the queue's
    /// ([`Queue::dial`]: a login the user must do, or a changed host key, puts it in `needs login`). A runner whose
    /// recorded bundle is not the hub's gets the hub's first ([`Registry::upgrade_bundle`]), so `serve` starts from
    /// it; a failed copy is said in its row and it starts from the one it has. The record it was linked with.
    ///
    /// The restart is the hub's own: a link lost from its start to its end is no strike ([`Queue::restart_planned`]).
    pub async fn connect(&self, rec: &Record) -> Result<Record, RegError> {
        self.cfg
            .queue
            .restart_planned(&rec.name)
            .await
            .map_err(owner)?;
        let _planned = RestartEnds {
            q: &self.cfg.queue,
            name: &rec.name,
        };
        if let Some(old) = self.cfg.queue.session(&rec.name).await.map_err(owner)? {
            self.close_link(&rec.name, &old).await;
        }
        let rec = match self.upgrade_bundle(rec).await {
            Ok(up) => {
                saman::lock(&self.stale).remove(&rec.name);
                match up {
                    Some(new) => {
                        tracing::info!(
                            "runners: {}: bundle {} copied (was {}); serve starts from it",
                            rec.name,
                            new.bundle,
                            rec.bundle
                        );
                        new
                    }
                    None => rec.clone(),
                }
            }
            // a refused open (the sessions are taken, a login stands in the way) is the link's own answer, not a failed
            // copy: it is said as it is, never shelved as a stale bundle
            Err(e @ RegError::Refused(_)) => return Err(e),
            Err(e) => {
                tracing::warn!(
                    "runners: {}: the hub's bundle was not copied: {e}",
                    rec.name
                );
                saman::lock(&self.stale).insert(
                    rec.name.clone(),
                    format!("the hub's bundle was not copied: {e}"),
                );
                rec.clone()
            }
        };
        let rec = &rec;
        let cfg = self.serve_cfg(rec).await?;
        // the record's opt-ins ride with the link in one message: no first hello is judged without them
        let (q, t) = (&self.cfg.queue, &*self.cfg.transport);
        let dialled = q.dial(t, &cfg, remote_of(rec)).await;
        self.opened(&rec.name, dialled.map_err(RegError::from))?;
        // the caller's list shows the link's state, not the `unreachable` of a dial not yet answered
        self.cfg
            .queue
            .settled(&rec.name, super::queue::HELLO_SETTLE)
            .await;
        Ok(rec.clone())
    }

    /// The records a test plays, put in the store before the hub's start links them ([`super::played::seed`]).
    #[cfg(feature = "test-hooks")]
    pub async fn seed_played(&self, dir: &std::path::Path) {
        super::played::seed(&*self.cfg.store, dir).await;
    }

    /// Registered runner NAME's record (this machine's, `local`, is no registered runner: [`Self::local_stored`]).
    async fn record(&self, name: &str) -> Result<Record, RegError> {
        self.runners()
            .await?
            .into_iter()
            .find(|r| r.name == name)
            .ok_or_else(|| refused(format!("no runner named {name}")))
    }

    /// The runner as the list shows it.
    async fn view(&self, r: &Record) -> Result<wire::Runner, RegError> {
        let row = self.cfg.queue.runner(&r.name).await.map_err(owner)?;
        let (state, strikes, last_strike, passed) = match row {
            Some(row) => (row.state, row.strikes, row.last, row.checked),
            None => (wire::RunnerStatus::NotConnected, 0, None, None),
        };
        // a bundle copy in progress is the runner's state: the link is not up until it ends
        let state = match self.copy_state(&r.name) {
            Some(detail) => wire::RunnerStatus::Copying { detail },
            None => state,
        };
        // the last passing health check, as the job store keeps the runner's health
        let checked = passed.map(|t| t as f64);
        let jobs = self.cfg.queue.runner_jobs(&r.name).await.map_err(owner)?;
        let terms = self.cfg.queue.free_terms(&r.name).await.map_err(owner)?;
        let load = self.cfg.queue.load(&r.name).await.map_err(owner)?;
        let reserve = self.reserve_of(&r.name).await?;
        // the machine's facts are the queue's, read now; a runner not probed yet has none (0 and empty)
        let facts = self.cfg.queue.runner_facts(&r.name).await.map_err(owner)?;
        let probe = facts.as_ref().and_then(|f| f.probe.clone());
        let features = if r.name == super::queue::LOCAL {
            // this machine's opt-ins as `PROJECT:FEATURE`, from its record (their one store)
            r.enabled
                .iter()
                .map(|(f, p)| format!("{p}:{}", f.name()))
                .collect()
        } else {
            facts
                .as_ref()
                .map(|f| f.features.clone())
                .unwrap_or_default()
        };
        Ok(wire::Runner {
            name: r.name.clone(),
            host: r.host.clone(),
            trust: r.trust,
            role: r.role,
            accept: r.accept,
            root: r.root.clone(),
            prefix: r.prefix.clone(),
            arch: r.arch.clone(),
            os: r.os.clone(),
            cores: probe.as_ref().map_or(0, |p| p.cores),
            mem_mib: probe.as_ref().map_or(0, |p| p.mem_mib),
            disk_free_gb: facts.as_ref().and_then(|f| f.disk_free_gb).unwrap_or(0),
            podman: probe.as_ref().map(|p| p.podman.clone()).unwrap_or_default(),
            linger: r.linger,
            landlock_abi: probe.as_ref().map_or(0, |p| p.landlock_abi),
            features,
            speed: r.speed,
            state,
            strikes,
            last_strike,
            jobs,
            checked,
            reserve_mib: reserve.mib,
            reserve_threads: reserve.threads,
            away_reserve_mib: reserve.away_mib,
            dedicated_reserve_mib: reserve.dedicated_mib,
            dedicated_reserve_threads: reserve.dedicated_threads,
            // the terms of its controller's last state: before its first, nothing is said
            no_room: terms
                .filter(|_| jobs == 0)
                .and_then(|t| no_room(&r.name, r.role, t)),
            stale_bundle: self.stale_bundle(&r.name),
            paused_by: r.paused.as_ref().map(|p| p.by.clone()),
            // the queue knows the link, not the registry: the `runners/list` handler fills it in
            link: None,
            presence: load.as_ref().map(|l| match l.mode {
                forseti::ceiling::Mode::Present => wire::Presence::Present,
                forseti::ceiling::Mode::Away => wire::Presence::Away,
            }),
            load: load.map(|l| wire::MemLoad {
                ours_mib: l.ours_mib,
                others_mib: l.others_mib,
                frozen: l.frozen,
            }),
        })
    }

    /// The runners, by name.
    pub async fn list(&self) -> Result<Vec<wire::Runner>, RegError> {
        let mut out = Vec::new();
        for r in self.runners().await? {
            out.push(self.view(&r).await?);
        }
        // this machine's own runner is the hub's machine, `local`: shown once, by the machine list, never as a row of
        // the registered runners (its record is kept with theirs, for what the user set on it)
        Ok(out)
    }

    /// NAME's health check now: a Mac's toolchains installed again (any new pin), linked again when its link is gone,
    /// then the queue's check at its next tick. While the runner's bundle is being copied it answers at once with where
    /// the copy stands, without the lock: the copy holds the runner's sessions, so a check could do nothing there, and
    /// only `upgrade` (which changes the bundle too) waits for it.
    pub async fn check(self: &Arc<Self>, name: &str) -> Result<wire::Runner, RegError> {
        if self.copy_state(name).is_some() {
            let rec = self.record(name).await?;
            return self.view(&rec).await;
        }
        let name = name.to_string();
        self.turn(
            &name.clone(),
            move |me| async move { me.checked(&name).await },
        )
        .await
    }

    async fn checked(&self, name: &str) -> Result<wire::Runner, RegError> {
        let rec = self.record(name).await?;
        // the sessions are free for one command only while serve isn't running on them (a Mac's attempts outlive
        // the link); the probe at the new link reads the toolchains
        let tools = rec.os.starts_with("macos") && !(self.cfg.toolchains)().is_empty();
        if tools {
            if let Some(old) = self.cfg.queue.session(name).await.map_err(owner)? {
                self.close_link(name, &old).await;
            }
            let cfg = self.record_cfg(&rec);
            self.mac_toolchains(&cfg, &rec.root, &rec.bundle).await;
        }
        let linked = self
            .cfg
            .queue
            .runner(name)
            .await
            .map_err(owner)?
            .is_some_and(|r| {
                !matches!(
                    r.state,
                    wire::RunnerStatus::Unreachable | wire::RunnerStatus::Sleeping
                )
            });
        if tools || !linked {
            self.connect(&rec).await?;
        }
        self.cfg.queue.check_now(name).await.map_err(owner)?;
        self.view(&rec).await
    }

    /// NAME benched again.
    pub async fn bench(self: &Arc<Self>, name: &str) -> Result<wire::Runner, RegError> {
        let name = name.to_string();
        self.turn(
            &name.clone(),
            move |me| async move { me.benched(&name).await },
        )
        .await
    }

    async fn benched(&self, name: &str) -> Result<wire::Runner, RegError> {
        let mut rec = self.record(name).await?;
        let img = rec.image.clone().ok_or_else(|| {
            refused(format!(
                "{name} has no image to bench in: set runners.image, then add it again"
            ))
        })?;
        // the sessions are free for one command only while serve isn't running on them
        if let Some(old) = self.cfg.queue.session(name).await.map_err(owner)? {
            self.close_link(name, &old).await;
        }
        let speed = self.bench_run(&rec, &img).await;
        let again = self.connect(&rec).await;
        // the link may have moved it to the hub's bundle: the record keeps that
        if let Ok(linked) = &again {
            rec.bundle = linked.bundle.clone();
        }
        rec.speed = Some(speed?);
        self.cfg.store.put(&rec).await.map_err(failed)?;
        again?;
        self.view(&rec).await
    }

    /// NAME's trust, role, accept or reserves changed. A new role or reserve goes to the linked runner in a `machine`
    /// frame: no restart. A new island or IO limit starts `serve` again (they are its flags).
    pub async fn set(self: &Arc<Self>, p: wire::SetParams) -> Result<wire::Runner, RegError> {
        let name = p.name.as_str().to_owned();
        self.turn(&name, move |me| async move { me.changed(p).await })
            .await
    }

    async fn changed(&self, p: wire::SetParams) -> Result<wire::Runner, RegError> {
        let mut rec = self.record(p.name.as_str()).await?;
        let role = p.role.unwrap_or(rec.role);
        // the reserves are the machine's setting: a flag writes it; each key belongs to a role and stays over a change
        // of role (a machine of either role may have its own reserve)
        let edit = ReserveEdit {
            mib: Edit::set_or_keep(p.reserve_mib),
            threads: Edit::set_or_keep(p.reserve_threads),
            away_mib: Edit::set_or_keep(p.away_reserve_mib),
            dedicated_mib: Edit::set_or_keep(p.dedicated_reserve_mib),
            dedicated_threads: Edit::set_or_keep(p.dedicated_reserve_threads),
        };
        check_reserve(edit.apply_to(self.reserve_of(&rec.name).await?))?;
        // the island stays until it is set again; empty removes it (`serve` checks it at its start)
        let island = match &p.island {
            Some(cpus) if cpus.is_empty() => None,
            Some(cpus) => Some(cpus.to_string()),
            None => rec.island.clone(),
        };
        let io_pct = io_pct_after(rec.io_pct, p.io_pct);
        let relink = island != rec.island || io_pct != rec.io_pct;
        let old = rec.clone();
        rec.trust = p.trust.unwrap_or(rec.trust);
        rec.role = role;
        rec.io_pct = io_pct;
        rec.island = island;
        rec.accept = p.accept.unwrap_or(rec.accept);
        rec.battery_pause = p.battery_ok.map_or(rec.battery_pause, |ok| !ok);
        self.cfg.store.put(&rec).await.map_err(failed)?;
        // the setting is written once the record is kept (a write that fails puts the old record back), before the start
        // that reads it
        if let Err(e) = self.write_reserve(&rec.name, edit).await {
            annall::done(self.cfg.store.put(&old).await, "registry");
            return Err(e);
        }
        self.cfg
            .queue
            .set_runner(
                &rec.name,
                forseti_trust(rec.trust),
                forseti_accept(rec.accept),
            )
            .await
            .map_err(owner)?;
        // the role and the reserve keys go to the linked runner as one `machine` frame, in the same session
        self.cfg
            .queue
            .set_machine(&rec.name, forseti_role(rec.role))
            .await
            .map_err(owner)?;
        if rec.battery_pause != old.battery_pause {
            self.cfg
                .queue
                .set_battery_pause(&rec.name, rec.battery_pause)
                .await
                .map_err(owner)?;
        }
        if relink {
            self.connect(&rec).await?;
        }
        self.view(&rec).await
    }

    /// FEATURE allowed (or not) on runner NAME for the jobs of a project; `serve` starts again with it.
    pub async fn feature(
        self: &Arc<Self>,
        p: wire::FeatureParams,
    ) -> Result<wire::Runner, RegError> {
        // this machine is the runner `local`: its opt-ins are kept in its own record, never dialled
        if p.name.as_str() == super::queue::LOCAL {
            return self.local_feature(p).await;
        }
        let name = p.name.as_str().to_owned();
        self.turn(&name, move |me| async move {
            let mut rec = me.record(p.name.as_str()).await?;
            set_feature(
                &mut rec.enabled,
                rec.trust,
                p.project.as_str(),
                p.feature.as_str(),
                p.on,
            )?;
            me.cfg.store.put(&rec).await.map_err(failed)?;
            me.connect(&rec).await?;
            me.view(&rec).await
        })
        .await
    }

    /// NAME back in rotation, with no strikes.
    pub async fn unbench(self: &Arc<Self>, name: &str) -> Result<wire::Runner, RegError> {
        let name = name.to_string();
        self.turn(&name.clone(), move |me| async move {
            let rec = me.record(&name).await?;
            me.cfg.queue.unbench(&name).await.map_err(owner)?;
            me.view(&rec).await
        })
        .await
    }

    /// NAME removed: our units, slices and containers there stopped, its folder deleted, its link and record gone.
    /// Refused while a job is on it.
    pub async fn remove(self: &Arc<Self>, name: &str) -> Result<(), RegError> {
        let name = name.to_string();
        self.turn(
            &name.clone(),
            move |me| async move { me.removed(&name).await },
        )
        .await
    }

    async fn removed(&self, name: &str) -> Result<(), RegError> {
        let rec = self.record(name).await?;
        let session = self.cfg.queue.session(name).await.map_err(owner)?;
        self.cfg
            .queue
            .remove_runner(name)
            .await
            .map_err(|e| refused(e.message()))?;
        if let Some(s) = session {
            self.close_link(name, &s).await;
        }
        let cfg = self.base_cfg(&rec.name, &rec.host);
        let script = format!(
            "podman ps -a --filter label=drgnx.runner={hub} --format '{{{{.Names}}}}' | grep -E '^{prefix}-' | xargs -r podman rm -f; \
             systemctl --user list-units --all --plain --no-legend '{prefix}*' | awk '{{print $1}}' | xargs -r systemctl --user stop; \
             systemctl --user list-units --all --plain --no-legend 'drgnx-runner*.slice' | awk '{{print $1}}' | xargs -r systemctl --user stop; \
             systemctl --user reset-failed 2>/dev/null; \
             podman images --format '{{{{.Repository}}}}:{{{{.Tag}}}}' | grep -F {tags} | xargs -r podman rmi >/dev/null 2>&1; \
             rm -r -- {root}",
            hub = self.cfg.hub_id,
            prefix = rec.prefix,
            tags = quote(&image_tag(&rec.prefix, "@sha256:")),
            root = quote(&rec.root),
        );
        let gone = self.sh_ok(&cfg, &script, &[], LONG).await;
        self.cfg.transport.stop(name).await;
        gone?;
        self.cfg.queue.forget_health(name).await.map_err(owner)?;
        self.cfg.store.remove(name).await.map_err(failed)?;
        // the machine's reserve keys go with it: a runner added again under the name starts from its profile's own
        let both = ReserveEdit {
            mib: Edit::Clear,
            threads: Edit::Clear,
            away_mib: Edit::Clear,
            dedicated_mib: Edit::Clear,
            dedicated_threads: Edit::Clear,
        };
        annall::done(self.write_reserve(name, both).await, "registry");
        Ok(())
    }
}

/// A root the hub may delete: absolute, plain characters, below the user's home or two folders deep, never the home.
fn check_root(root: &str, home: &str) -> Result<(), RegError> {
    let plain = root
        .chars()
        .all(|c| !c.is_control() && c != '\'' && c != '"' && c != '\\');
    let depth = root.split('/').filter(|s| !s.is_empty()).count();
    if !root.starts_with('/') || !plain || root.contains("/../") || root.ends_with("/..") {
        return Err(refused(format!(
            "the runner folder {root:?} must be an absolute path without quotes, backslashes or `..`"
        )));
    }
    if root.trim_end_matches('/') == home.trim_end_matches('/') || depth < 2 {
        return Err(refused(format!(
            "the runner folder {root:?} must be a folder of its own, never the home folder or a top-level one"
        )));
    }
    Ok(())
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn host_facts(f: &hofr::Facts) -> HostFacts {
    HostFacts {
        arch: f.arch.clone(),
        os: f.os.clone(),
        cores: f.cores,
        mem_mib: f.mem_mib,
        disk_free_gb: f.disk_free_gb,
        podman: f.podman_version.clone(),
        linger: f.linger,
        landlock_abi: f.landlock_abi,
        battery: f.battery,
    }
}

/// Everything a probe found missing, `limits` included.
fn all_missing(p: &Probe) -> Vec<Missing> {
    let mut m = p.missing.clone();
    if let Some(why) = &p.limits {
        m.push(Missing {
            what: format!("container jobs can't be capped here: {why}"),
            fix: "run podman on the systemd cgroup manager with the memory, pids and cpu controllers delegated to the user".into(),
        });
    }
    if p.facts.is_none() && m.is_empty() {
        m.push(Missing {
            what: "the host's probe returned no facts".into(),
            fix: "run `sleipnir serve` there by hand and read what it says".into(),
        });
    }
    m
}

/// The queue's view of record REC: what the queue places by, and the opt-ins the user allowed, given with the link in one
/// message.
fn remote_of(rec: &Record) -> RemoteRunner {
    RemoteRunner {
        name: rec.name.clone(),
        trust: forseti_trust(rec.trust),
        accept: forseti_accept(rec.accept),
        os: if rec.os.starts_with("macos") {
            forseti::Os::Macos
        } else {
            forseti::Os::Linux
        },
        arch: rec.arch.clone(),
        // the grace of a lingering runner: whether it lingers is its `hello`'s word at each link (`Remote::grace`), never
        // the record's of its add
        grace_s: RunnerCfg::LINGER_GRACE.as_secs(),
        image: rec.image.clone(),
        role: forseti_role(rec.role),
        enabled: rec.enabled.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::redial::RedialRound;
    use super::*;

    // [D] pure (audits D5, D7): the queue's view of a record carries its opt-ins (taken with the link, in one message),
    // and the grace a lingering runner gets whatever the record said of linger at its add: the runner's `hello` says
    // whether it lingers now
    #[test]
    fn the_queues_view_carries_the_opt_ins_and_the_linger_grace() {
        let mut r: Record = serde_json::from_value(serde_json::json!({
            "name": "desktop", "host": "h", "trust": "mine", "role": "dedicated", "accept": "all", "root": "/r",
            "prefix": "drgnx-", "bundle": "b", "arch": "x86_64", "os": "fedora 45", "cores": 10, "mem_mib": 1,
            "disk_free_gb": 1, "podman": "", "linger": false, "landlock_abi": 0
        }))
        .unwrap();
        r.enabled = [(Feature::Render, ProjectId::from("drgnx"))].into();
        let q = remote_of(&r);
        assert_eq!(q.grace_s, 600, "the hello decides");
        assert_eq!(q.enabled, r.enabled);
    }

    // [D] a local `sh` runs the wrapper as the runner's shell does
    #[test]
    fn a_remote_scripts_exit_status_is_its_own() {
        saman::entry(|b| {
            for (script, out, code) in [
                ("true", "", 0),
                ("false", "", 1),
                ("echo hi; exit 3", "hi", 3),
                ("printf 'a\\nb'; false", "a\nb", 1),
            ] {
                let o = crate::proc::Command::new("sh")
                    .args(["-c", &wrapped(script)])
                    .output(b)
                    .unwrap();
                let got = parse_out(&String::from_utf8_lossy(&o.stdout));
                assert_eq!(got, Some((out.to_string(), code)), "{script}");
            }
            assert_eq!(parse_out("no marker"), None);
        })
        .unwrap();
    }

    // [D] pure
    #[test]
    fn a_name_comes_from_the_hosts_first_label() {
        assert_eq!(default_name("desktop"), "desktop");
        assert_eq!(default_name("me@build-1.tail1234.ts.net"), "build-1");
        assert_eq!(default_name("10.0.0.7"), "10");
        assert_eq!(default_name("-x"), "x");
        assert_eq!(default_name("..."), "runner");
        assert_eq!(default_name(&"a".repeat(80)).len(), NAME_MAX);
    }

    // [D] pure
    #[test]
    fn the_runner_folder_is_never_the_home_or_a_top_level_folder() {
        assert!(check_root("/users/u/.drgnx-runner", "/users/u").is_ok());
        assert!(check_root("/srv/runner", "/users/u").is_ok());
        for bad in [
            "/",
            "/users/u",
            "/users/u/",
            "/tmp",
            "rel/x",
            "/a/../b",
            "/a/b'c",
            "/a/\nb",
        ] {
            assert!(check_root(bad, "/users/u").is_err(), "{bad:?}");
        }
    }

    // [D] pure
    #[test]
    fn a_refusal_lists_every_item_with_its_fix() {
        let t = refusal_text(&[
            Missing {
                what: "cgroup v2 controllers memory pids cpu delegated".into(),
                fix: "enable delegation".into(),
            },
            Missing {
                what: "git".into(),
                fix: "install git".into(),
            },
        ]);
        for want in ["cgroup v2", "enable delegation", "git", "install git"] {
            assert!(t.contains(want), "{want}: {t}");
        }
    }

    // [D] pure: a runner has one name end to end: the record's, which the hub keys its runners and its "mine" check by.
    // `serve` named itself by its host name when it was given none, so a desktop recorded as `desktop` stamped its rows
    // `fedora`, and the hub took its own runner's rows for a stranger's (x1a288c6ba1b2, 2026-12-18)
    #[test]
    fn serve_is_given_the_name_of_its_record() {
        let r: Record = serde_json::from_value(serde_json::json!({
            "name": "desktop", "host": "h", "trust": "mine", "role": "dedicated", "accept": "all", "root": "/r",
            "prefix": "drgnx-", "bundle": "b", "arch": "x86_64", "os": "fedora 45", "cores": 10, "mem_mib": 1,
            "disk_free_gb": 1, "podman": "", "linger": true, "landlock_abi": 0
        }))
        .unwrap();
        let cmd = serve_command(&r, "hub1");
        let at = cmd.iter().position(|a| a == "--name").expect("--name");
        assert_eq!(cmd[at + 1], "desktop", "{cmd:?}");
    }

    // [D] pure: a record kept before the allowances existed has none; each allowance becomes its `serve` flag
    #[test]
    fn the_accounts_allowances_reach_serve() {
        let mut r: Record = serde_json::from_value(serde_json::json!({
            "name": "m", "host": "h", "trust": "mine", "role": "dedicated", "accept": "all", "root": "/r",
            "prefix": "drgnx-", "bundle": "b", "arch": "aarch64", "os": "macos 15.6", "cores": 10, "mem_mib": 1,
            "disk_free_gb": 1, "podman": "", "linger": true, "landlock_abi": 0
        }))
        .unwrap();
        assert!(serve_flags(&r).is_empty());
        r.allow_admin = true;
        assert_eq!(serve_flags(&r), ["--allow-admin"]);
        r.allow_own_account = true;
        assert_eq!(serve_flags(&r), ["--allow-own-account", "--allow-admin"]);
        // the IO limit reaches `serve` too (Task 23: the desktop's 35)
        r.io_pct = Some(35);
        assert_eq!(
            serve_flags(&r)[2..],
            ["--io-pct".to_string(), "35".to_string()]
        );
        r.io_pct = None;
        // the timing island reaches `serve` at every start
        r.island = Some("0-5,12-17".into());
        assert_eq!(
            serve_flags(&r)[2..],
            ["--island".to_string(), "0-5,12-17".to_string()]
        );
        // the opt-ins reach `serve` too, one flag per project and feature
        r.enabled = [(Feature::Render, ProjectId::from("drgnx"))].into();
        assert_eq!(
            serve_flags(&r)[4..],
            ["--feature".to_string(), "drgnx:render".to_string()]
        );
        // a `mine` Linux runner's kvm is a fact for every project; a Mac or another trust sends none
        assert!(!serve_flags(&r).contains(&"*:kvm".to_string()));
        r.os = "fedora 45".into();
        assert!(serve_flags(&r).contains(&"*:kvm".to_string()));
        // so is build-net, whose consent the hub checks (placement spec decision 2)
        assert!(serve_flags(&r).contains(&"*:build-net".to_string()));
        r.trust = Trust::MyCloud;
        assert!(!serve_flags(&r).contains(&"*:kvm".to_string()));
        assert!(!serve_flags(&r).contains(&"*:build-net".to_string()));
    }

    // [D] pure (Task 23): `runners/set` with an IO limit changes it; without one the kept limit stays
    #[test]
    fn a_set_io_limit_wins_and_an_absent_one_keeps_the_old() {
        assert_eq!(io_pct_after(None, Some(35)), Some(35));
        assert_eq!(io_pct_after(Some(20), Some(35)), Some(35));
        assert_eq!(io_pct_after(Some(20), None), Some(20));
        assert_eq!(io_pct_after(None, None), None);
    }

    // [D] pure: a feature is on per project and runner, off again by name; an unknown one or a project key that could
    // carry a second argument is refused, whatever the state
    #[test]
    fn features_are_set_per_project() {
        let mut e = BTreeSet::new();
        set_feature(&mut e, Trust::Mine, "drgnx", "render", true).unwrap();
        set_feature(&mut e, Trust::Mine, "drgnx", "render", true).unwrap();
        set_feature(&mut e, Trust::Mine, "other", "render", true).unwrap();
        assert_eq!(e.len(), 2, "{e:?}");
        set_feature(&mut e, Trust::Mine, "drgnx", "render", false).unwrap();
        assert_eq!(e, [(Feature::Render, ProjectId::from("other"))].into());
        for (p, f) in [
            ("drgnx", "gpu"),
            ("a b", "kvm"),
            ("", "kvm"),
            ("a:b", "kvm"),
        ] {
            assert!(
                matches!(
                    set_feature(&mut e, Trust::Mine, p, f, true),
                    Err(RegError::Refused(_))
                ),
                "{p} {f}"
            );
        }
        assert_eq!(e.len(), 1);
    }

    // [D] pure: ptrace is a `mine` runner's opt-in for one project; shared and my-cloud runners refuse it with the reason
    #[test]
    fn ptrace_maps_only_on_mine_for_its_project() {
        let mut e = BTreeSet::new();
        set_feature(&mut e, Trust::Mine, "drgnx", "ptrace", true).unwrap();
        assert_eq!(e, [(Feature::Ptrace, ProjectId::from("drgnx"))].into());
        for t in [Trust::Shared, Trust::MyCloud] {
            let mut e = BTreeSet::new();
            let err = set_feature(&mut e, t, "drgnx", "ptrace", true).unwrap_err();
            assert!(
                matches!(err, RegError::Refused(ref m) if m.contains("only on a `mine`")),
                "{err:?}"
            );
            assert!(e.is_empty());
        }
        // turning it off is always allowed
        let mut e: BTreeSet<_> = [(Feature::Ptrace, ProjectId::from("drgnx"))].into();
        set_feature(&mut e, Trust::Shared, "drgnx", "ptrace", false).unwrap();
        assert!(e.is_empty());
    }

    // [D] pure (the nested-containers design, 2): nested-containers is a `mine` runner's opt-in for one project, as
    // ptrace; shared and my-cloud runners refuse it with the reason; the error for an unknown name lists it
    #[test]
    fn nested_containers_maps_only_on_mine_for_its_project() {
        let mut e = BTreeSet::new();
        set_feature(&mut e, Trust::Mine, "drgnx", "nested-containers", true).unwrap();
        assert_eq!(
            e,
            [(Feature::NestedContainers, ProjectId::from("drgnx"))].into()
        );
        for t in [Trust::Shared, Trust::MyCloud] {
            let mut e = BTreeSet::new();
            let err = set_feature(&mut e, t, "drgnx", "nested-containers", true).unwrap_err();
            assert!(
                matches!(err, RegError::Refused(ref m) if m.contains("only on a `mine`") && m.contains("nested-containers")),
                "{err:?}"
            );
            assert!(e.is_empty());
        }
        let err =
            set_feature(&mut BTreeSet::new(), Trust::Mine, "drgnx", "nest", true).unwrap_err();
        assert!(
            matches!(err, RegError::Refused(ref m) if m.contains("nested-containers")),
            "{err:?}"
        );
    }

    // [D] pure
    #[test]
    fn quoting_keeps_a_word_one_word() {
        assert_eq!(quote("a b"), "'a b'");
        assert_eq!(quote("it's"), r"'it'\''s'");
    }

    use super::super::local::{Admission, LocalRunner};
    use super::super::queue::QueueCfg;
    use super::budgeted::{Budgeted, NOW};
    use super::redial::{Wake, wake_on};

    // [D] (runner networking design §8; no tick): the redial loop wakes for a change of the hub's addresses and for its
    // one deadline, each alone; a source that ended is told once and is not waited on again. Each wait is bounded, so a
    // wake that does not come fails in seconds.
    #[test]
    fn the_redial_wait_wakes_on_an_address_change_and_its_deadline() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let r = rig(b).await;
                let q = &r.reg.cfg.queue;
                let (tx, rx) = tokio::sync::watch::channel(0u64);
                let mut addresses = Some(rx);
                let hour = Duration::from_secs(3600);
                let bound = Duration::from_secs(10);
                // nothing came: only the deadline wakes it
                assert_eq!(
                    crate::clock::timeout(bound, wake_on(q, &mut addresses, Duration::ZERO)).await,
                    Ok(Wake::Due)
                );
                // the hub's addresses changed
                tx.send_modify(|n| *n += 1);
                assert_eq!(
                    crate::clock::timeout(bound, wake_on(q, &mut addresses, hour)).await,
                    Ok(Wake::Address(true))
                );
                // the source of the addresses ended: told once, then not waited on
                drop(tx);
                assert_eq!(
                    crate::clock::timeout(bound, wake_on(q, &mut addresses, hour)).await,
                    Ok(Wake::Address(false))
                );
                assert!(addresses.is_none());
            })
        })
        .unwrap();
    }

    fn lost_r1() -> crate::runners::link::LinkEvent {
        crate::runners::link::LinkEvent::Lost {
            runner: "r1".into(),
            why: "test".into(),
        }
    }

    // [D] (same design) a runner's lost link, applied by the hand-fed queue, wakes the redial wait
    #[test]
    fn the_redial_wait_wakes_on_a_lost_link() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let r = rig(b).await;
                let q = &r.reg.cfg.queue;
                let mut addresses = None;
                r.q.on_link(lost_r1(), 0);
                assert_eq!(
                    crate::clock::timeout(
                        Duration::from_secs(10),
                        wake_on(q, &mut addresses, Duration::from_secs(3600))
                    )
                    .await,
                    Ok(Wake::Lost)
                );
            })
        })
        .unwrap();
    }

    // [D] (same design) a lost link that the owner thread applies from its mailbox (the production path: a session's
    // event goes to `send_link`) wakes the redial wait through the owner's own announcement
    #[test]
    fn a_lost_link_the_owner_thread_applies_wakes_the_redial_wait() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let r = rig(b).await;
                let q = &r.reg.cfg.queue;
                let mut addresses = None;
                r.q.send_link(lost_r1()).await;
                assert_eq!(
                    crate::clock::timeout(
                        Duration::from_secs(10),
                        wake_on(q, &mut addresses, Duration::from_secs(3600))
                    )
                    .await,
                    Ok(Wake::Lost)
                );
            })
        })
        .unwrap();
    }

    /// A registry over [`Budgeted`] with runner `r1` recorded (not linked yet), its queue fed by its links' events.
    struct Rig {
        reg: Arc<Registry>,
        q: crate::runners::queue::TestQueue,
        rec: Record,
        store: Arc<MemStore>,
        opened: Arc<Mutex<Vec<Vec<String>>>>,
        opens: Arc<tokio::sync::Notify>,
        /// The transport's [`Budgeted::sh_fail`], [`Budgeted::part`] and [`Budgeted::inputs`].
        sh_fail: Arc<Mutex<Option<String>>>,
        part: Arc<Mutex<Option<u64>>>,
        inputs: Arc<Mutex<Vec<(String, usize)>>>,
        /// The transport's [`Budgeted::keys`].
        keys: Arc<Mutex<Option<super::super::hostkey::HostKeys>>>,
        serve_end: Arc<Mutex<Option<super::budgeted::ServeEnd>>>,
        /// The transport's [`Budgeted::refuse`]; only the rows of `link_close` that need the test hooks set it.
        #[cfg(feature = "test-hooks")]
        refuse: Arc<Mutex<Option<String>>>,
        /// The transport's [`Budgeted::slow_probe`]; only the rows of `probe_end` that need the test hooks set it.
        #[cfg(feature = "test-hooks")]
        slow_probe: Arc<Mutex<Option<u32>>>,
        _pump: crate::clock::Spawned<()>,
        _dir: tempfile::TempDir,
        /// The stop tree of the registry's owners; strict, and the last field: the registry's drop asks its owners first.
        _owners: saman::tree::Tree,
    }

    async fn rig(b: &saman::Blocking) -> Rig {
        rig_with(b, None, None).await
    }

    /// [`rig`] with the hub's bundle for x86_64 holding SLEIPNIR (none: no bundle), and every `sh -c` on the runner
    /// failing with SH_FAIL.
    async fn rig_with(b: &saman::Blocking, sleipnir: Option<&[u8]>, sh_fail: Option<&str>) -> Rig {
        rig_gated(b, sleipnir, sh_fail, None, None).await
    }

    /// [`rig_with`], every `sh -c` answering only once GATE has a place for it (a copy that takes its time).
    async fn rig_gated(
        b2: &saman::Blocking,
        sleipnir: Option<&[u8]>,
        sh_fail: Option<&str>,
        gate: Option<Arc<tokio::sync::Semaphore>>,
        writer: Option<ReserveWriter>,
    ) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let (at, bytes) = (dir.path().to_path_buf(), sleipnir.map(<[u8]>::to_vec));
        let local = saman::blocking::FS
            .run("leidangr-test-rig", move |b| {
                if let Some(bytes) = bytes {
                    hub_bundle(b, &at, &bytes);
                }
                LocalRunner::new(b, Admission::Fixed(1), &at)
            })
            .await
            .unwrap();
        let opened = Arc::new(Mutex::new(vec![]));
        let opens = Arc::new(tokio::sync::Notify::new());
        let (q, links) = Queue::for_test(
            b2,
            QueueCfg {
                hub_id: "h".into(),
                exec_root: dir.path().join("exec"),
                local,
                store: dir.path().join("jobs.db"),
                disks: urdr::disk::Disks::default(),
            },
        );
        // the registry asks the owner thread, which holds every message until its restore has run
        q.restore_owned(crate::runners::queue::Kept::default(), Default::default())
            .await
            .unwrap();
        let pump = q.feed_links(links, NOW);
        let rec: Record = serde_json::from_value(serde_json::json!({
            "name": "r1", "host": "h", "trust": "mine", "role": "dedicated", "accept": "all", "root": "/r",
            "prefix": "drgnx-", "bundle": "b", "arch": "x86_64", "os": "fedora 45", "cores": 8, "mem_mib": 16384,
            "disk_free_gb": 100, "podman": "5", "linger": true, "landlock_abi": 0
        }))
        .unwrap();
        // its bundle passed a check at 5
        q.proven("r1", 5);
        let store = Arc::new(MemStore::default());
        store.put(&rec).await.unwrap();
        let sh_fail = Arc::new(Mutex::new(sh_fail.map(str::to_string)));
        let part = Arc::new(Mutex::new(None));
        let inputs = Arc::new(Mutex::new(vec![]));
        let keys = Arc::new(Mutex::new(None));
        let (serve_end, refuse) = (Arc::new(Mutex::new(None)), Arc::new(Mutex::new(None)));
        let slow_probe = Arc::new(Mutex::new(None));
        let reg = Registry::new(Cfg {
            transport: Arc::new(Budgeted {
                budget: Arc::new(tokio::sync::Semaphore::new(3)),
                opened: opened.clone(),
                opens: opens.clone(),
                sh_fail: sh_fail.clone(),
                gate,
                part: part.clone(),
                inputs: inputs.clone(),
                keys: keys.clone(),
                serve_end: serve_end.clone(),
                refuse: refuse.clone(),
                slow_probe: slow_probe.clone(),
            }),
            store: store.clone(),
            queue: q.clone(),
            hub_id: "h".into(),
            hub_boot_id: String::new(),
            runtime_dir: dir.path().to_path_buf(),
            bundles: dir.path().to_path_buf(),
            bundle_foreign: None,
            images: Arc::new(Vec::<String>::new),
            toolchains: Arc::new(Vec::<String>::new),
        });
        let reg = Arc::new(match writer {
            Some(w) => reg.with_reserve_writer(w),
            None => reg,
        });
        let owners = saman::tree::Tree::strict("registry-test", saman::tree::Mode::InOrder);
        reg.start(&owners);
        Rig {
            _owners: owners,
            reg,
            q,
            rec,
            store,
            opened,
            opens,
            sh_fail,
            part,
            inputs,
            keys,
            serve_end,
            #[cfg(feature = "test-hooks")]
            refuse,
            #[cfg(feature = "test-hooks")]
            slow_probe,
            _pump: pump,
            _dir: dir,
        }
    }

    /// The hub's x86_64 bundle under BUNDLES, its `sleipnir` holding BYTES: a whole bundle (the other files hold
    /// [`FILLER`]), as a copy refuses a bundle that lacks one.
    fn hub_bundle(b: &saman::Blocking, bundles: &std::path::Path, bytes: &[u8]) {
        eitri::fs::create_dir_all(b, bundles.join("x86_64")).unwrap();
        eitri::replace_file(b, &bundles.join("x86_64/sleipnir"), bytes).unwrap();
        for (name, filler) in FILLER {
            eitri::replace_file(b, &bundles.join("x86_64").join(name), filler).unwrap();
        }
    }

    /// The program each `serve` the rig started ran from (its argv's first word), in order.
    fn serves(r: &Rig) -> Vec<String> {
        saman::lock(&r.opened)
            .iter()
            .filter(|c| c.get(1).is_some_and(|w| w == "serve"))
            .map(|c| c[0].clone())
            .collect()
    }

    /// The record the store holds for r1.
    async fn stored(r: &Rig) -> Record {
        r.store.list().await.unwrap().remove(0)
    }

    /// r1's record with a feature allowed and an IO limit set, as the user left them, its bundle `b` (an old hub's).
    async fn with_choices(r: &Rig) -> Record {
        let mut rec = r.rec.clone();
        rec.io_pct = Some(35);
        rec.enabled = BTreeSet::from([(Feature::Render, ProjectId::from("drgnx"))]);
        r.store.put(&rec).await.unwrap();
        rec
    }

    // [D] (the org hub, 2026-11-28: a new hub kept the desktop on its old `sleipnir`, whose pongs carry no clock):
    // a link to a runner whose recorded bundle is not the hub's copies the hub's bundle, records it, and starts `serve`
    // from it, the user's features, profile and IO limit kept
    #[test]
    fn a_new_hub_with_an_old_bundle_record_upgrades_on_connect() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let r = rig_with(b, Some(b"the new sleipnir"), None).await;
                let rec = with_choices(&r).await;
                r.reg.connect(&rec).await.unwrap();
                let v = bundle_version(b"the new sleipnir");
                let after = stored(&r).await;
                assert_eq!(after.bundle, v, "recorded");
                assert_eq!(
                    (after.role, after.io_pct, after.enabled.clone()),
                    (rec.role, rec.io_pct, rec.enabled.clone()),
                    "the user's choices kept"
                );
                assert_eq!(serves(&r), vec![format!("/r/bin/{v}/sleipnir")]);
                let copied = saman::lock(&r.opened)
                    .iter()
                    .any(|c| c[0] == "sh" && c[2].contains(&format!("/r/bin/{v}")));
                assert!(copied, "the bundle went to its folder");
                until_ready(&r.q).await;
                let row = r.reg.list().await.unwrap().remove(0);
                assert_eq!(
                    (row.state, row.stale_bundle),
                    (wire::RunnerStatus::Ready, None)
                );
            })
        })
        .unwrap();
    }

    /// A rig whose hub bundle has all three files (`sleipnir` 2 MB, `drgnx-key` and the px 1 MB each) and whose copy
    /// commands each wait for a place in GATE: the start's copy of a bundle that takes its time.
    async fn rig_copying(b: &saman::Blocking, gate: Arc<tokio::sync::Semaphore>) -> Rig {
        let sleipnir = vec![7u8; 2_000_000];
        let r = rig_gated(b, Some(&sleipnir[..]), None, Some(gate), None).await;
        with_choices(&r).await;
        for file in ["drgnx-key", "drgnx-px-x86_64-linux-musl"] {
            eitri::replace_file_async(
                &r._dir.path().join("x86_64").join(file),
                &vec![1u8; 1_000_000],
            )
            .await
            .unwrap();
        }
        r
    }

    /// STEP, which ends by an event; WHAT did not come in 30 s. The bound is real time and only for a failure: the store,
    /// the files and the queue answer from threads of their own, so a count of executor turns can run out before them on a
    /// loaded machine.
    async fn bounded<T>(what: impl Fn() -> String, step: impl Future<Output = T>) -> T {
        let given = stund::real::timeout(Duration::from_secs(30), step).await;
        given.unwrap_or_else(|_| panic!("not in 30 s: {}", what()))
    }

    /// START (the hub's start task) polled until the copy has opened its N-th copy command (each holds the runner's
    /// sessions until its gate place comes; a part's size question is none). Each open wakes the wait.
    async fn until_copy_command<S: std::future::Future<Output = ()> + Unpin>(
        start: &mut S,
        r: &Rig,
        n: usize,
    ) {
        let copies = || {
            let opened = saman::lock(&r.opened);
            let copy = |c: &&Vec<String>| c[0] == "sh" && !c[2].contains("wc -c");
            opened.iter().filter(copy).count()
        };
        let what = || format!("copy command {n} of the start, opened: {}", copies());
        bounded(what, async {
            while copies() < n {
                tokio::select! {
                    biased;
                    () = &mut *start => panic!("the start ended before its copy command {n} opened"),
                    () = r.opens.notified() => {}
                }
            }
        })
        .await;
    }

    /// A `check` of r1 while START's copy holds the sessions: its answer (the start polled meanwhile, as the hub's task
    /// is). The copy cannot end here, for its gate has no place until the test adds one, so an answer that comes is one
    /// the check gave without the copy. The check reads the runners' store and the queue, which answer from threads of
    /// their own: a count of executor turns would run out before they reply on a loaded machine, so the only bound is
    /// real time, for a failure. None: it was still waiting for the copy.
    async fn check_while_copying<S: std::future::Future<Output = ()> + Unpin>(
        start: &mut S,
        r: &Rig,
    ) -> Option<Result<wire::Runner, RegError>> {
        let check = r.reg.check("r1");
        tokio::pin!(check);
        let bound = stund::real::sleep(Duration::from_secs(30));
        tokio::pin!(bound);
        tokio::select! {
            biased;
            answer = &mut check => Some(answer),
            () = &mut *start => panic!("the start ended with its copy held"),
            () = &mut bound => None,
        }
    }

    // [D] (the org hub's real-path rerun, 2026-11-29: `runner check desktop` answered "sessions are open already" for
    // minutes after the start; item 11, the user: "queue it after the switch"): a `check` that arrives while the start
    // copies the bundle answers at once with where the copy stands, never waiting for it and never refused, and the
    // answer changes as the copy goes on; once the copy ends the state is the link's own
    #[test]
    fn a_check_during_the_starts_bundle_copy_answers_at_once_with_the_copy_state() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let gate = Arc::new(tokio::sync::Semaphore::new(0));
                let r = rig_copying(b, gate.clone()).await;
                let mut start = Box::pin(r.reg.connect_all());
                until_copy_command(&mut start, &r, 1).await;
                let row = check_while_copying(&mut start, &r)
                    .await
                    .expect("the check waited for the copy")
                    .expect("the check was refused during the copy");
                assert_eq!(
                    row.state.text(),
                    "copying the bundle (1 of 5, 0 MB of 4 MB)"
                );
                // the first file is in: the second is on its way, and the list says the same
                gate.add_permits(1);
                until_copy_command(&mut start, &r, 2).await;
                let row = check_while_copying(&mut start, &r)
                    .await
                    .expect("the check waited for the copy")
                    .expect("the check was refused during the copy");
                assert_eq!(
                    row.state.text(),
                    "copying the bundle (2 of 5, 2 MB of 4 MB)"
                );
                assert_eq!(
                    state(&r.reg).await,
                    row.state.text(),
                    "the list says it too"
                );
                // the copy ends: the start ends, the copy is recorded and the state is the link's own
                gate.add_permits(100);
                bounded(|| "the start's end".into(), start).await;
                assert_eq!(
                    stored(&r).await.bundle,
                    bundle::version(&[
                        ("sleipnir", &vec![7u8; 2_000_000]),
                        ("drgnx-key", &vec![1u8; 1_000_000]),
                        ("drgnx-njosn", b"njosn"),
                        ("drgnx-view", b"view"),
                        ("drgnx-px-x86_64-linux-musl", &vec![1u8; 1_000_000]),
                    ]),
                    "the start's copy was recorded (the version holds every file)"
                );
                assert!(
                    !state(&r.reg).await.starts_with("copying"),
                    "the copy ended: {}",
                    state(&r.reg).await
                );
            })
        })
        .unwrap();
    }

    // [D]: only `upgrade` waits for the copy (it changes the bundle, as the copy does); and a start whose caller is
    // dropped still runs its turn to its end (no half-done copy), which then leaves no copy state behind
    #[test]
    fn an_upgrade_waits_for_the_copy_and_a_dropped_start_ends_the_copy_state() {
        saman::entry(|b| {
        saman::block_on_current(async move {
            let gate = Arc::new(tokio::sync::Semaphore::new(0));
            let r = rig_copying(b, gate.clone()).await;
            let mut start = Box::pin(r.reg.connect_all());
            until_copy_command(&mut start, &r, 1).await;
            {
                let upgrade = r.reg.upgrade("r1");
                tokio::pin!(upgrade);
                for _ in 0..500 {
                    tokio::select! {
                        biased;
                        answer = &mut upgrade => panic!("the upgrade answered during the copy: {answer:?}"),
                        () = &mut start => panic!("the start ended with its copy held"),
                        () = tokio::task::yield_now() => {}
                    }
                }
            }
            drop(start);
            // the turn of the dropped start runs on: the copy is still under way until it ends, and `serve` opens after it
            assert!(state(&r.reg).await.starts_with("copying"));
            gate.add_permits(100);
            bounded(|| "the dropped start's serve".into(), async {
                while serves(&r).is_empty() {
                    r.opens.notified().await;
                }
            })
            .await;
            let left = state(&r.reg).await;
            assert!(
                !left.starts_with("copying"),
                "the dropped start left its copy state: {left}"
            );
            // the turn that runs holds the registry: the rig ends its owners, which wait for it
            r._owners.stop(&saman::Cancel::new()).await;
        })
    }).unwrap();
    }

    // [D]: a copy that fails ends the copy state too: the runner is linked and ready on the bundle it has
    #[test]
    fn a_failed_copy_ends_the_copy_state() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let r = rig_with(
                    b,
                    Some(b"the new sleipnir"),
                    Some("No space left on device"),
                )
                .await;
                let rec = with_choices(&r).await;
                r.reg.connect(&rec).await.unwrap();
                until_ready(&r.q).await;
                assert_eq!(state(&r.reg).await, "ready");
            })
        })
        .unwrap();
    }

    // [D]: a copy that fails leaves the runner on the bundle it has, linked and running; its row says why, and the
    // record still names the old bundle
    #[test]
    fn a_failed_bundle_copy_keeps_the_old_one_running_and_says_why() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let r = rig_with(
                    b,
                    Some(b"the new sleipnir"),
                    Some("No space left on device"),
                )
                .await;
                let rec = with_choices(&r).await;
                r.reg.connect(&rec).await.unwrap();
                assert_eq!(stored(&r).await.bundle, "b");
                assert_eq!(serves(&r), vec!["/r/bin/b/sleipnir".to_string()]);
                until_ready(&r.q).await;
                let row = r.reg.list().await.unwrap().remove(0);
                assert_eq!(row.state, wire::RunnerStatus::Ready);
                let why = row.stale_bundle.unwrap_or_default();
                assert!(why.contains("No space left on device"), "{why}");
            })
        })
        .unwrap();
    }

    // [D] (placement spec §11 M8): a bundle copy that failed is tried again by the hub itself, no `runner upgrade` asked:
    // the runner keeps the bundle it has meanwhile, and once a copy goes through it is recorded, `serve` starts from it
    // and the row's stale mark is gone
    #[test]
    fn a_failed_bundle_copy_retries_by_itself() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let r = rig_with(
                    b,
                    Some(b"the new sleipnir"),
                    Some("No space left on device"),
                )
                .await;
                let rec = with_choices(&r).await;
                r.reg.connect(&rec).await.unwrap();
                assert_eq!(stored(&r).await.bundle, "b");
                // the disk has room again
                *saman::lock(&r.sh_fail) = None;
                r.reg.retry_stale().await;
                let v = bundle_version(b"the new sleipnir");
                assert_eq!(stored(&r).await.bundle, v, "recorded");
                assert_eq!(
                    serves(&r).last(),
                    Some(&format!("/r/bin/{v}/sleipnir")),
                    "serve starts from it"
                );
                until_ready(&r.q).await;
                assert_eq!(r.reg.list().await.unwrap().remove(0).stale_bundle, None);
            })
        })
        .unwrap();
    }

    // [D] the tries a file of a bundle copy gets in a row are the setting `jobs.sizing.bundle-tries` (three by default):
    // a copy that fails opens one more set of sessions for each try, so 4 tries open three more than 1
    #[test]
    fn a_changed_bundle_tries_changes_how_often_a_file_is_tried() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let r = rig_with(
                    b,
                    Some(b"the new sleipnir"),
                    Some("No space left on device"),
                )
                .await;
                let rec = with_choices(&r).await;
                let table = Arc::new(Mutex::new(serde_json::json!({"bundle-tries": 1})));
                let read = table.clone();
                r.reg
                    .cfg
                    .queue
                    .read_sizing(Arc::new(move || saman::lock(&read).clone()));
                let before = saman::lock(&r.opened).len();
                r.reg.connect(&rec).await.unwrap();
                let one = saman::lock(&r.opened).len() - before;
                *saman::lock(&table) = serde_json::json!({"bundle-tries": 4});
                let before = saman::lock(&r.opened).len();
                r.reg.connect(&rec).await.unwrap();
                let four = saman::lock(&r.opened).len() - before;
                assert_eq!(four, one + 3, "three more tries of the same file");
            })
        })
        .unwrap();
    }

    // [D] (placement spec §11 M8): the redial loop is what tries a failed copy again: not before STALE_RETRY has passed,
    // and on its own once it has
    #[test]
    fn the_redial_loop_retries_a_failed_copy_every_stale_retry() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let r = rig_with(
                    b,
                    Some(b"the new sleipnir"),
                    Some("No space left on device"),
                )
                .await;
                let rec = with_choices(&r).await;
                r.reg.connect(&rec).await.unwrap();
                *saman::lock(&r.sh_fail) = None;
                let mut round = RedialRound::new(0);
                r.reg
                    .redial_round(&mut round, STALE_RETRY.as_secs() - 1)
                    .await;
                assert_eq!(stored(&r).await.bundle, "b", "not yet");
                r.reg.redial_round(&mut round, STALE_RETRY.as_secs()).await;
                assert_eq!(
                    stored(&r).await.bundle,
                    bundle_version(b"the new sleipnir"),
                    "tried again by the loop"
                );
            })
        })
        .unwrap();
    }

    // [D] (placement spec §11 M8): a copy cut off part way leaves its `.part` file; the next copy sends only the rest,
    // appended to it, and the whole file is checked against its sum before it takes its name
    #[test]
    fn a_bundle_copy_resumes_from_its_part() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let sleipnir = vec![7u8; 2_000_000];
                let r = rig_with(b, Some(&sleipnir[..]), None).await;
                *saman::lock(&r.part) = Some(1_500_000);
                let rec = with_choices(&r).await;
                r.reg.connect(&rec).await.unwrap();
                let writes: Vec<(String, usize)> = saman::lock(&r.inputs)
                    .iter()
                    .filter(|(s, _)| s.contains("sleipnir.part") && !s.contains("wc -c"))
                    .cloned()
                    .collect();
                assert_eq!(writes.len(), 1, "{writes:?}");
                assert_eq!(writes[0].1, 500_000, "only the rest is sent");
                assert!(writes[0].0.contains(">>"), "appended: {}", writes[0].0);
                assert!(
                    writes[0].0.contains("sha256sum -c"),
                    "checked: {}",
                    writes[0].0
                );
                assert_eq!(stored(&r).await.bundle, bundle_version(&sleipnir));
            })
        })
        .unwrap();
    }

    // [D]: a hub whose bundle folder is another build's (its manifest names another commit or runner protocol) copies
    // none of it: the runner keeps the bundle it has, linked and running, and its row says to run `ratatoskr update`
    #[test]
    fn a_hub_with_a_foreign_bundle_copies_none_and_says_run_update() {
        saman::entry(|b| {
        saman::block_on_current(async move {
            let mut r = rig_with(b, Some(b"the new sleipnir"), None).await;
            // no job holds the registry yet: the one handle
            Arc::get_mut(&mut r.reg).unwrap().cfg.bundle_foreign = Some(
                "the hub's bundle is not its own build (bundle c1 proto 1, hub c2 proto 2): run ratatoskr update"
                    .into(),
            );
            let rec = with_choices(&r).await;
            let linked = r.reg.connect(&rec).await;
            assert!(linked.is_ok(), "the runner stays linked: {linked:?}");
            assert_eq!(stored(&r).await.bundle, "b", "the record is as it was");
            assert_eq!(serves(&r), vec!["/r/bin/b/sleipnir".to_string()]);
            let v = bundle_version(b"the new sleipnir");
            let copied = saman::lock(&r.opened)
                .iter()
                .any(|c| c[0] == "sh" && c[2].contains(&format!("/r/bin/{v}")));
            assert!(!copied, "no file of the foreign bundle went to the runner");
            until_ready(&r.q).await;
            let row = r.reg.list().await.unwrap().remove(0);
            let why = row.stale_bundle.unwrap_or_default();
            assert!(why.contains("run ratatoskr update"), "{why}");
        })
    }).unwrap();
    }

    // [D]: `runners/upgrade` is the door for the same: the runner drained (nothing ran there), the hub's bundle copied,
    // recorded, `serve` started again from it on a linked runner, the user's choices kept; the new bundle is unproven
    // until its canary passes (w5f commit 8)
    #[test]
    fn runner_upgrade_moves_a_linked_runner_to_the_hubs_bundle() {
        saman::entry(|b2| {
            saman::block_on_current(async move {
                let r = rig_with(b2, None, None).await;
                let rec = with_choices(&r).await;
                r.reg.connect(&rec).await.unwrap();
                until_ready(&r.q).await;
                // the hub is upgraded under it: a new bundle where its was
                let at = r._dir.path().to_path_buf();
                saman::blocking::FS
                    .run("leidangr-test-bundle", move |b| {
                        hub_bundle(b, &at, b"newer")
                    })
                    .await
                    .unwrap();
                let ticks = ticking(&r.q);
                let row = r.reg.upgrade("r1").await;
                ticks.abort();
                assert!(row.is_ok(), "{row:?}");
                let state = row.map(|w| w.state).ok();
                assert!(
                    matches!(
                        state,
                        Some(wire::RunnerStatus::Unproven { .. } | wire::RunnerStatus::Ready)
                    ),
                    "the new bundle's check runs: {state:?}"
                );
                assert!(
                    !matches!(r.q.runner_on_owner("r1").map(|w| w.checked), Some(Some(5))),
                    "the old bundle's check no longer proves it"
                );
                until_ready(&r.q).await;
                let v = bundle_version(b"newer");
                assert_eq!(stored(&r).await.bundle, v);
                assert_eq!(
                    serves(&r),
                    vec![
                        "/r/bin/b/sleipnir".to_string(),
                        format!("/r/bin/{v}/sleipnir")
                    ]
                );
                assert_eq!(stored(&r).await.io_pct, Some(35));
            })
        })
        .unwrap();
    }

    /// Lets the link's tasks and the pump run, the queue ticking, until runner r1 is `ready` (an unproven one's check
    /// runs on those ticks, so the ticks go on until it passed).
    async fn until_ready(q: &Queue) {
        let row = || format!("r1 ready: {:?}", q.runner_on_owner("r1"));
        bounded(row, async {
            while !q.runner_on_owner("r1").is_some_and(|r| r.state.is_ready()) {
                q.tick(NOW);
                tokio::task::yield_now().await;
            }
        })
        .await;
    }

    /// The queue ticking at NOW as the hub's does, until the handle drops.
    fn ticking(q: &Arc<Queue>) -> crate::clock::Spawned<()> {
        let q = q.clone();
        crate::clock::spawn("test:tick", async move {
            loop {
                q.tick(NOW);
                tokio::task::yield_now().await;
            }
        })
    }

    /// The first runner's state in the list's words.
    async fn state(reg: &Registry) -> String {
        reg.list().await.unwrap()[0].state.text()
    }

    // [D] the org hub, 2026-11-28 (`runners/set` and `runners/feature` refused every other time with "desktop's
    // sessions are open already"): a linked runner's new profile, then a feature, each start `serve` again on the
    // sessions the old link let go of; both succeed and the runner ends `ready`
    #[test]
    fn a_new_profile_and_a_feature_relink_a_linked_runner() {
        saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b).await;
            r.reg.connect(&r.rec).await.unwrap();
            until_ready(&r.q).await;
            let set: wire::SetParams =
                serde_json::from_value(serde_json::json!({"name": "r1", "io_pct": 35})).unwrap();
            let after = r.reg.set(set).await;
            assert!(after.is_ok(), "the new profile: {after:?}");
            assert_eq!(after.unwrap().state, wire::RunnerStatus::Ready);
            let on: wire::FeatureParams = serde_json::from_value(
                serde_json::json!({"name": "r1", "project": "drgnx", "feature": "render", "on": true}),
            )
            .unwrap();
            let after = r.reg.feature(on).await;
            assert!(after.is_ok(), "the feature: {after:?}");
            assert_eq!(after.unwrap().state, wire::RunnerStatus::Ready);
        })
    }).unwrap();
    }

    // [D] the org hub, 2026-11-28 (`runner add` answered `unreachable` for a runner it had linked): what a link
    // shows once `connect` returns is the link's settled state, its `hello-ok` heard
    #[test]
    fn a_link_shows_its_settled_state_when_connect_returns() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let r = rig(b).await;
                r.reg.connect(&r.rec).await.unwrap();
                assert_eq!(state(&r.reg).await, "ready");
            })
        })
        .unwrap();
    }

    // [D] the org hub, 2026-11-28 (a check passed at 04:36, the list still said 04:31, the time of `add`): after a
    // passing health check the list shows that check's time
    #[test]
    fn a_passing_health_check_is_the_lists_checked_time() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let r = rig(b).await;
                r.reg.connect(&r.rec).await.unwrap();
                until_ready(&r.q).await;
                assert_eq!(r.reg.list().await.unwrap()[0].checked, Some(5.0));
                r.q.check_now("r1").await.unwrap();
                r.q.tick(NOW);
                let row = || format!("the check's time: {:?}", r.q.runner_on_owner("r1"));
                bounded(row, async {
                    loop {
                        // the probe's answer, the clock and the canary's pass come back through the pump; the next tick judges
                        r.q.tick(NOW + 1);
                        if r.reg.list().await.unwrap()[0].checked == Some((NOW + 1) as f64) {
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                })
                .await;
            })
        })
        .unwrap();
    }

    mod bundle_files;
    mod finish_add;
    mod hostkey;
    mod link_close;
    mod pause;
    mod probe_end;
    mod reserve_moves;
    mod role;
}
