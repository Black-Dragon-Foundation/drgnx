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

use super::link;
use super::queue::{Queue, RemoteRunner};
use super::ssh_config;
use super::transport::{Channels, LinkError, Transport};
use super::{NAME_MAX, Remote, RunnerCfg};
use forseti::{Accept as FAccept, ProjectId, RunnerTrust};
use mimir::BoxFuture;
use runstav::methods::runners::{
    self as wire, Accept, AddParams, Effective, HostFacts, Missing, Probed, Profile, Trust,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sleipnir::linux::podman::Feature;
use sleipnir::proto::{Frame, FrameWriter, PROTO_VERSION};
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
/// How many times in a row one file of a bundle copy is tried, each from where the last stopped.
const BUNDLE_TRIES: u32 = 3;
/// How often a runner whose bundle copy failed is given the hub's bundle again ([`Registry::retry_stale`]).
const STALE_RETRY: Duration = Duration::from_secs(600);

/// What [`Registry::redial_lost`] keeps from one second to the next: each runner's backoff clock, and when the failed
/// bundle copies are tried again.
struct RedialRound {
    clocks: std::collections::HashMap<String, super::transport::RedialClock>,
    next_retry: u64,
}

impl RedialRound {
    /// A round started at NOW: the first retry of a failed copy is one [`STALE_RETRY`] later.
    fn new(now: u64) -> Self {
        Self {
            clocks: Default::default(),
            next_retry: now + STALE_RETRY.as_secs(),
        }
    }
}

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

/// A runner as the hub keeps it. The facts are from the probe at `add` (and each check); the rest is the user's.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub name: String,
    pub host: String,
    pub trust: Trust,
    pub profile: Profile,
    pub accept: Accept,
    pub root: String,
    pub prefix: String,
    /// The folder under `<root>/bin/` the hub copied the bundle to: a hash of its `sleipnir`.
    pub bundle: String,
    pub arch: String,
    pub os: String,
    pub cores: u32,
    pub mem_mib: u64,
    pub disk_free_gb: u64,
    pub podman: String,
    pub linger: bool,
    pub landlock_abi: u32,
    #[serde(default)]
    pub features: Vec<String>,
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
    /// A workstation's reserve for its user, MiB, when the user set one (`--reserve-mib`); `serve` gets it at every
    /// start.
    #[serde(default)]
    pub reserve_mib: Option<u64>,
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
    /// The memory the host had available at its last probe, MiB: the runner list's room for jobs until the runner's
    /// first ready.
    #[serde(default)]
    pub mem_available_mib: Option<u64>,
}

/// Where the records are kept.
pub trait Store: Send + Sync {
    fn list(&self) -> BoxFuture<'_, Result<Vec<Record>, String>>;
    fn put<'a>(&'a self, r: &'a Record) -> BoxFuture<'a, Result<(), String>>;
    fn remove<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), String>>;
}

/// Records in memory: the hub's tests and the fleet's.
#[derive(Default)]
pub struct MemStore(Mutex<BTreeMap<String, Record>>);

impl Store for MemStore {
    fn list(&self) -> BoxFuture<'_, Result<Vec<Record>, String>> {
        Box::pin(async move { Ok(saman::lock(&self.0).values().cloned().collect()) })
    }

    fn put<'a>(&'a self, r: &'a Record) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            saman::lock(&self.0).insert(r.name.clone(), r.clone());
            Ok(())
        })
    }

    fn remove<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            saman::lock(&self.0).remove(name);
            Ok(())
        })
    }
}

/// Records as entities of kind `runner` in the graph, written as `("hub", Class::System)`.
pub struct UrdrStore(pub norn::store::CoordDb);

impl Store for UrdrStore {
    fn list(&self) -> BoxFuture<'_, Result<Vec<Record>, String>> {
        Box::pin(async move {
            let rows = self
                .0
                .read(|c| norn::read::runners::list(c, "runner"))
                .await
                .map_err(|e| e.to_string())?;
            Ok(rows
                .into_iter()
                .filter_map(
                    |(name, data)| match serde_json::from_value::<Record>(data) {
                        Ok(r) => Some(r),
                        Err(e) => {
                            tracing::warn!("runners: the record of {name} is unreadable: {e}");
                            None
                        }
                    },
                )
                .collect())
        })
    }

    fn put<'a>(&'a self, r: &'a Record) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let (name, data) = (
                r.name.clone(),
                serde_json::to_value(r).map_err(|e| e.to_string())?,
            );
            let meta =
                urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "runners/registry");
            self.0
                .write(meta, move |tx| {
                    norn::write::runners::put(tx, "runner", &name, data).map(|_| ())
                })
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn remove<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let name = name.to_string();
            let meta =
                urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "runners/registry");
            self.0
                .write(meta, move |tx| {
                    norn::write::runners::remove(tx, "runner", &name)
                })
                .await
                .map_err(|e| e.to_string())
        })
    }
}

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
    /// The built bundles: `<arch>/sleipnir` (and `drgnx-key`, `drgnx-px-<arch>-linux-musl`), as `drgnx build runner-bundle` leaves them.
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
    /// One change at a time: an `add`, `set` or `remove` of a runner never interleaves with another.
    busy: tokio::sync::Mutex<()>,
    /// Why a runner still runs an older bundle than the hub's: its last link's copy failed, and why (by name).
    stale: Mutex<BTreeMap<String, String>>,
    /// Where each runner's bundle copy stands while one runs (by name): written only by [`Registry::copy_bundle`],
    /// through [`CopyEnds`], which removes the entry however the copy ends (done, failed, or the call dropped).
    copying: Mutex<BTreeMap<String, Copying>>,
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

/// The version a bundle is copied under: the first 16 hex of its `sleipnir`'s sha256 (`<root>/bin/<version>/`).
pub(super) fn bundle_version(sleipnir: &[u8]) -> String {
    hex(&Sha256::digest(sleipnir))[..16].to_string()
}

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

fn profile_word(p: Profile) -> &'static str {
    match p {
        Profile::Dedicated => "dedicated",
        Profile::Workstation => "workstation",
    }
}

/// `serve`'s flags for what the user allowed of RECORD's account, a workstation's set reserve, and the timing island.
fn serve_flags(r: &Record) -> Vec<String> {
    let mut f: Vec<String> = [
        (r.allow_own_account, "--allow-own-account"),
        (r.allow_admin, "--allow-admin"),
    ]
    .into_iter()
    .filter(|(on, _)| *on)
    .map(|(_, flag)| flag.to_string())
    .collect();
    if let Some(n) = r.reserve_mib {
        f.extend(["--reserve-mib".to_string(), n.to_string()]);
    }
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
            "{feature:?} is not a runner feature: sandbox, udmabuf, render, kvm, build-net or ptrace"
        )));
    };
    if feature == Feature::Ptrace && on && trust != Trust::Mine {
        return Err(refused(
            "ptrace lets a job trace the processes of its container: it is allowed only on a `mine` runner, never on a shared or my-cloud one",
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

/// The scheduler's limits for PROFILE with RESERVE_MIB (refused as [`forseti::Limits::with_reserve`] refuses).
fn limits(profile: Profile, reserve_mib: Option<u64>) -> villa::Result<forseti::Limits> {
    let p = match profile {
        Profile::Dedicated => forseti::Profile::Dedicated,
        Profile::Workstation => forseti::Profile::Workstation,
    };
    forseti::Limits::for_profile(p, 0, 1)
        .with_reserve(p, reserve_mib)
        .map_err(|e| villa::Error::invalid(e.to_string()))
}

/// A reserve for the user is a workstation's, of at least [`forseti::MIN_RESERVE_MIB`].
fn check_reserve(profile: Profile, reserve_mib: Option<u64>) -> Result<(), RegError> {
    limits(profile, reserve_mib)
        .map(|_| ())
        .map_err(|e| refused(e.message()))
}

/// Below this much memory for jobs, hardly a job fits: the runner list says the runner has no room.
const ROOM_MIB: i64 = 512;

/// What the runner list says of runner NAME when its floor and reserve leave no room for jobs in AVAILABLE_MIB: the
/// numbers, and the ways out (dedicated, or a smaller reserve while the reserve is above the minimum), each with what it
/// would leave. None while there is room, and for 0 (the runner couldn't read its memory).
fn no_room(
    name: &str,
    profile: Profile,
    reserve_mib: Option<u64>,
    available_mib: u64,
) -> Option<String> {
    if available_mib == 0 {
        return None;
    }
    let l = limits(profile, reserve_mib).ok()?;
    let left =
        |l: &forseti::Limits| available_mib as i64 - l.floor_mib as i64 - l.reserve_user_mib as i64;
    let room = left(&l);
    if room >= ROOM_MIB {
        return None;
    }
    let mut m = format!(
        "{name} has no room for jobs: {available_mib} MiB available, less the floor of {} MiB",
        l.floor_mib
    );
    if profile == Profile::Dedicated {
        m.push_str(&format!(
            ", leaves {room} MiB; it takes jobs once more memory is free"
        ));
        return Some(m);
    }
    let d = limits(Profile::Dedicated, None).ok()?;
    m.push_str(&format!(
        " and your reserve of {} MiB, leaves {room} MiB. If nobody works at it, make it dedicated \
         (drgnx runner profile {name} dedicated: floor {} MiB, no reserve, leaves {} MiB)",
        l.reserve_user_mib,
        d.floor_mib,
        left(&d)
    ));
    let min = forseti::MIN_RESERVE_MIB;
    if l.reserve_user_mib > min {
        let small = limits(profile, Some(min)).ok()?;
        m.push_str(&format!(
            "; or keep a smaller reserve (drgnx runner profile {name} workstation --reserve-mib {min} leaves {} MiB)",
            left(&small)
        ));
    }
    m.push('.');
    Some(m)
}

/// What `serve`'s `hello-ok` and `probe-result` said.
struct Probe {
    boot_id: String,
    linger: bool,
    facts: Option<sleipnir::proto::Facts>,
    missing: Vec<Missing>,
    limits: Option<String>,
    features: Vec<String>,
    /// The memory the host had available, MiB.
    mem_available_mib: u64,
}

impl Registry {
    pub fn new(cfg: Cfg) -> Registry {
        if let Some(why) = &cfg.bundle_foreign {
            tracing::error!("runners: {why}: no runner gets this bundle");
        }
        Registry {
            cfg,
            busy: tokio::sync::Mutex::new(()),
            stale: Mutex::default(),
            copying: Mutex::default(),
        }
    }

    fn base_cfg(&self, name: &str, host: &str) -> RunnerCfg {
        let idle = vec!["true".to_string()];
        RunnerCfg {
            name: name.into(),
            host: host.into(),
            linger: true,
            cloud: None,
            remote: Remote {
                control: idle.clone(),
                bulk_in: idle.clone(),
                bulk_out: idle,
            },
        }
    }

    /// The config that runs `serve` for RECORD on the runner.
    fn serve_cfg(&self, r: &Record) -> RunnerCfg {
        let mut c = self.base_cfg(&r.name, &r.host);
        c.linger = r.linger;
        c.remote.control = vec![
            format!("{}/bin/{}/sleipnir", r.root, r.bundle),
            "serve".into(),
            "--root".into(),
            r.root.clone(),
            "--prefix".into(),
            r.prefix.clone(),
            "--hub-id".into(),
            self.cfg.hub_id.clone(),
            "--profile".into(),
            profile_word(r.profile).into(),
        ];
        c.remote.control.extend(serve_flags(r));
        // the sync channels are Task 20's; until then they hold the sessions open and carry nothing
        c.remote.bulk_in = vec!["cat".into()];
        c.remote.bulk_out = vec!["cat".into()];
        c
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
        let channels = self.cfg.transport.open(&c).await?;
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
                annall::done(tx.shutdown().await, "registry");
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
        let cfg = self.serve_cfg(r);
        let channels = self.cfg.transport.open(&cfg).await?;
        let Channels {
            control,
            bulk_in,
            bulk_out,
        } = channels;
        let _held = (bulk_in, bulk_out, control.err);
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
                        mem_available_mib,
                    })) => result = Some((facts, missing, limits, features, mem_available_mib)),
                    Ok(Some(_)) => {}
                    Ok(None) => {
                        return Err(failed(format!("{name}: serve ended before it answered")));
                    }
                    Err(e) => return Err(failed(format!("{name}: {e}"))),
                }
            }
            Ok((hello.expect("hello-ok"), result.expect("probe-result")))
        };
        let ((boot_id, linger, mut missing), (facts, more, limits, features, mem_available_mib)) =
            crate::clock::timeout(PROBE, read).await.map_err(|_| {
                failed(format!(
                    "{}: serve didn't answer in {} s",
                    cfg.name,
                    PROBE.as_secs()
                ))
            })??;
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
            mem_available_mib,
        })
    }

    /// What applies to HOST's connection under the generated config (`ssh -G`), and what the host is: the facts of
    /// the runner contract, or everything it lacks. The host is not recorded; the bundle is put in its folder.
    pub async fn probe_host(&self, host: &str) -> Result<Probed, RegError> {
        let name = format!("probe-{:.8}", hex(&Sha256::digest(host.as_bytes())));
        let rc = self.base_cfg(&name, host);
        rc.check().map_err(|e| refused(e.message()))?;
        let (dir, at, text) = (
            self.cfg.runtime_dir.clone(),
            name.clone(),
            ssh_config::render(&rc),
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
        let _g = self.busy.lock().await;
        let staged = self.stage(&name, host, None, None, false, false).await;
        self.cfg.transport.stop(&name).await;
        let (rec, probe) = staged?;
        let _only_when_used_elsewhere = &rec;
        Ok(match probe.facts {
            Some(f) if all_missing(&probe).is_empty() => Probed {
                effective,
                facts: Some(host_facts(&f)),
                missing: vec![],
            },
            _ => Probed {
                effective,
                facts: None,
                missing: all_missing(&probe),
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
        tokio::fs::read(self.cfg.bundles.join(bundle_dir).join("sleipnir"))
            .await
            .map_err(|_| {
                refused(if mac {
                    format!(
                        "no runner bundle for {MAC_BUNDLE}: build it on a Mac with `bin/drgnx build runner-bundle --target {MAC_BUNDLE}` (macOS CI builds it)"
                    )
                } else {
                    format!(
                        "no runner bundle for {arch}: build it with `bin/drgnx build runner-bundle --arch {arch}`"
                    )
                })
            })
    }

    /// The hub's bundle for BUNDLE_DIR copied over CFG's sessions into `<ROOT>/bin/<version>/`, each file checked
    /// against its sum before it takes its name: the version (a hash of its `sleipnir`, the folder's name).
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
        let bundle = bundle_version(&sleipnir);
        let px = format!("drgnx-px-{arch}-linux-musl");
        // a Mac takes no keyed jobs and no containers: its bundle is `sleipnir` alone; its root is the runner account's
        // own, 0700, and its checksum tool is `shasum`
        let files: &[&str] = if mac {
            &["sleipnir"]
        } else {
            &["sleipnir", "drgnx-key", px.as_str()]
        };
        let (sum, made) = if mac {
            (
                "shasum -a 256 -c -",
                format!("mkdir -p {r}; chmod 700 {r}; ", r = quote(root)),
            )
        } else {
            ("sha256sum -c -", String::new())
        };
        // the files the hub has, with their sizes: what the runner's row says of the copy while it runs
        let mut present: Vec<(&str, u64)> = Vec::new();
        for &file in files {
            if file == "sleipnir" {
                present.push((file, sleipnir.len() as u64));
            } else if let Ok(m) = tokio::fs::metadata(dir.join(file)).await {
                present.push((file, m.len()));
            }
        }
        let total: u64 = present.iter().map(|&(_, n)| n).sum();
        let _ends = CopyEnds {
            copying: &self.copying,
            name: cfg.name.clone(),
        };
        let mut sent = 0;
        for (i, &(file, size)) in present.iter().enumerate() {
            saman::lock(&self.copying).insert(
                cfg.name.clone(),
                Copying {
                    file: i + 1,
                    files: present.len(),
                    sent,
                    total,
                },
            );
            let bytes = if file == "sleipnir" {
                sleipnir.clone()
            } else {
                match tokio::fs::read(dir.join(file)).await {
                    Ok(b) => b,
                    Err(_) => continue,
                }
            };
            let d = quote(&format!("{root}/bin/{bundle}"));
            // a few tries in a row, each from where the last one stopped (a lost link, a closed session); a refused
            // open is the link's own answer and ends the copy at once
            let mut tries = 0;
            loop {
                tries += 1;
                match self.send_file(cfg, &d, &made, sum, file, &bytes).await {
                    Ok(()) => break,
                    Err(e @ RegError::Refused(_)) => return Err(e),
                    Err(e) if tries >= BUNDLE_TRIES => return Err(e),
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
        if bundle_version(&sleipnir) == rec.bundle {
            return Ok(None);
        }
        let cfg = self.base_cfg(&rec.name, &rec.host);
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
    pub async fn retry_stale(&self) {
        let names: Vec<String> = saman::lock(&self.stale).keys().cloned().collect();
        for name in names {
            let _g = self.busy.lock().await;
            // another change (an upgrade, a remove) may have ended the mark meanwhile
            if self.stale_bundle(&name).is_none() {
                continue;
            }
            let Ok(rec) = self.record(&name).await else {
                continue;
            };
            // `connect` copies the bundle (a failure keeps the mark and the old bundle) and links it again
            match self.connect(&rec).await {
                Ok(_) => tracing::info!("runners: {name}: the hub's bundle was given again"),
                Err(e) => {
                    tracing::info!("runners: {name}: the bundle copy is tried again later: {e}")
                }
            }
        }
    }

    /// NAME given the hub's bundle now. It drains first: no new job goes there, and the upgrade waits for its jobs to
    /// end, at most [`forseti::drain::DRAIN_ABANDON_S`] (the whole-machine drain's limit); past it the upgrade is refused
    /// naming the attempts still running, and the runner keeps its bundle and takes jobs again (never half swapped).
    /// Drained, the bundle is copied and recorded, `serve` linked again from it, and the runner is unproven until its
    /// canary passes. A failed copy is the answer's error, and the runner keeps the bundle it has (and is linked again
    /// from it). The call dropped, the drain ends.
    pub async fn upgrade(&self, name: &str) -> Result<wire::Runner, RegError> {
        let _g = self.busy.lock().await;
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
        own_account: bool,
        admin: bool,
    ) -> Result<(Record, Probe), RegError> {
        let cfg = self.base_cfg(name, host);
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
            profile: Profile::Dedicated,
            accept: Accept::All,
            root,
            prefix,
            bundle,
            arch,
            os: String::new(),
            cores: 0,
            mem_mib: 0,
            disk_free_gb: 0,
            podman: String::new(),
            linger: true,
            landlock_abi: 0,
            features: vec![],
            speed: None,
            image: None,
            allow_own_account: own_account,
            allow_admin: admin,
            reserve_mib: None,
            io_pct: None,
            island: None,
            enabled: BTreeSet::new(),
            mem_available_mib: None,
        };
        let probe = self.probe_serve(&rec).await?;
        rec.linger = probe.linger;
        rec.mem_available_mib = Some(probe.mem_available_mib);
        if let Some(f) = &probe.facts {
            rec.os = f.os.clone();
            rec.cores = f.cores;
            rec.mem_mib = f.mem_mib;
            rec.disk_free_gb = f.disk_free_gb;
            rec.podman = f.podman_version.clone();
            rec.landlock_abi = f.landlock_abi;
            rec.features = probe.features.clone();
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
    pub async fn add(&self, p: AddParams) -> Result<wire::Runner, RegError> {
        let _g = self.busy.lock().await;
        let host = p.host.as_str().to_string();
        let name = p
            .name
            .as_ref()
            .map(|n| n.as_str().to_string())
            .unwrap_or_else(|| default_name(&host));
        self.base_cfg(&name, &host)
            .check()
            .map_err(|e| refused(e.message()))?;
        check_reserve(p.profile.unwrap_or(Profile::Dedicated), p.reserve_mib)?;
        let known = self.cfg.store.list().await.map_err(failed)?;
        if known.iter().any(|r| r.name == name) {
            return Err(refused(format!("{name} is a runner already")));
        }
        let staged = self
            .stage(
                &name,
                &host,
                p.root.as_ref().map(|r| r.as_str()),
                p.prefix.as_ref().map(|r| r.as_str()),
                p.allow_own_account,
                p.allow_admin,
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
        rec.profile = p.profile.unwrap_or(Profile::Dedicated);
        rec.reserve_mib = p.reserve_mib;
        rec.io_pct = p.io_pct;
        rec.accept = p.accept.unwrap_or(Accept::All);
        let cfg = self.base_cfg(&rec.name, &rec.host);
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
        // its bundle has passed no health check: no job goes there until its canary, due at its link, passes
        self.cfg
            .queue
            .set_unproven(&rec.name)
            .await
            .map_err(owner)?;
        if let Err(e) = self.connect(rec).await {
            annall::done(self.cfg.store.remove(&rec.name).await, "registry");
            annall::done(self.cfg.queue.forget_health(&rec.name).await, "registry");
            return Err(e);
        }
        Ok(())
    }

    /// The reference workload under the runner's caps, in IMG: its speed.
    async fn bench_run(&self, rec: &Record, img: &str) -> Result<f64, RegError> {
        let cfg = self.base_cfg(&rec.name, &rec.host);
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
    pub async fn connect(&self, rec: &Record) -> Result<Record, RegError> {
        if let Some(old) = self.cfg.queue.session(&rec.name).await.map_err(owner)? {
            old.close().await;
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
        let cfg = self.serve_cfg(rec);
        self.cfg
            .queue
            .dial(&*self.cfg.transport, &cfg, self.remote(rec, &cfg))
            .await?;
        // what it offered at its last probe, until its next health check reads them again
        self.cfg
            .queue
            .set_features(&rec.name, rec.features.clone())
            .await
            .map_err(owner)?;
        self.cfg
            .queue
            .set_enabled(&rec.name, rec.enabled.clone())
            .await
            .map_err(owner)?;
        // the caller's list shows the link's state, not the `unreachable` of a dial not yet answered
        self.cfg
            .queue
            .settled(&rec.name, super::queue::HELLO_SETTLE)
            .await;
        Ok(rec.clone())
    }

    fn remote(&self, rec: &Record, cfg: &RunnerCfg) -> RemoteRunner {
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
            grace_s: cfg.grace().as_secs(),
            image: rec.image.clone(),
        }
    }

    /// The records a test plays, put in the store before the hub's start links them ([`super::played::seed`]).
    #[cfg(feature = "test-hooks")]
    pub async fn seed_played(&self, dir: &std::path::Path) {
        super::played::seed(&*self.cfg.store, dir).await;
    }

    /// Every record linked, as the hub starts. A runner that can't be reached stays recorded (and `unreachable` in
    /// the list); `runners/check` links it again.
    pub async fn connect_all(&self) {
        let recs = match self.cfg.store.list().await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("runners: the registry is unreadable: {e}");
                return;
            }
        };
        for rec in recs {
            // one change at a time, as every other link is: a `check` or `upgrade` that comes meanwhile waits for this
            // one (bounded by the copy's own limit, [`LONG`], and the dial's bound), never refused for the sessions it holds
            let _g = self.busy.lock().await;
            if let Err(e) = self.connect(&rec).await {
                tracing::warn!("runners: {} isn't connected: {e}", rec.name);
            }
        }
    }

    /// Every runner whose link is lost dialled again on the backoff of [`super::transport::Redial`], for as long as
    /// the hub runs; a login or a host key it needs stays the user's to do (those runners are not `unreachable`).
    pub async fn redial_lost(self: Arc<Self>) {
        // each runner's backoff runs its own clock; this is the second they are looked at on
        let mut every_second = stund::Schedule::every(
            "lost runners are dialled on their own backoff",
            std::time::Duration::from_secs(1),
        );
        let mut round = RedialRound::new(crate::clock::wall_secs() as u64);
        loop {
            every_second.next().await;
            self.redial_round(&mut round, crate::clock::wall_secs() as u64)
                .await;
        }
    }

    /// One second of [`Self::redial_lost`] at NOW: a failed bundle copy tried again when its time is due, then every lost
    /// runner whose backoff is up dialled again.
    async fn redial_round(&self, round: &mut RedialRound, now: u64) {
        // a failed bundle copy is tried again on its own, every STALE_RETRY (placement spec §11 M8)
        if now >= round.next_retry {
            round.next_retry = now + STALE_RETRY.as_secs();
            self.retry_stale().await;
        }
        let Ok(recs) = self.cfg.store.list().await else {
            return;
        };
        round
            .clocks
            .retain(|n, _| recs.iter().any(|r| &r.name == n));
        for rec in recs {
            let out = self
                .cfg
                .queue
                .needs_redial(&rec.name)
                .await
                .unwrap_or(false);
            if !round
                .clocks
                .entry(rec.name.clone())
                .or_default()
                .tick(out, now)
            {
                continue;
            }
            let _g = self.busy.lock().await;
            match self.connect(&rec).await {
                Ok(_) => tracing::info!("runners: {} is dialled again", rec.name),
                Err(e) => tracing::info!("runners: {} is still out of reach: {e}", rec.name),
            }
        }
    }

    async fn record(&self, name: &str) -> Result<Record, RegError> {
        self.cfg
            .store
            .list()
            .await
            .map_err(failed)?
            .into_iter()
            .find(|r| r.name == name)
            .ok_or_else(|| refused(format!("no runner named {name}")))
    }

    /// This machine as the runner `local`, in the record every runner has: a machine, with its opt-ins as
    /// `PROJECT:FEATURE`. It is never stored (the queue holds its opt-ins in `runtime.db`) and never dialled; the list
    /// shows it through [`Self::view`], so its row is built as any runner's is.
    async fn local_record(&self) -> Result<Record, RegError> {
        let features = self.cfg.queue.local_features().await.map_err(owner)?;
        Ok(Record {
            name: super::queue::LOCAL.into(),
            host: super::queue::LOCAL.into(),
            trust: Trust::Mine,
            profile: Profile::Workstation,
            accept: Accept::All,
            root: String::new(),
            prefix: String::new(),
            bundle: String::new(),
            arch: std::env::consts::ARCH.into(),
            os: std::env::consts::OS.into(),
            cores: 0,
            mem_mib: 0,
            disk_free_gb: 0,
            podman: String::new(),
            linger: false,
            landlock_abi: 0,
            features: features
                .iter()
                .map(|(f, p)| format!("{p}:{}", f.name()))
                .collect(),
            speed: None,
            image: None,
            allow_own_account: false,
            allow_admin: false,
            reserve_mib: None,
            io_pct: None,
            island: None,
            enabled: BTreeSet::new(),
            mem_available_mib: None,
        })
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
        let available = self.cfg.queue.available_mib(&r.name).await.map_err(owner)?;
        Ok(wire::Runner {
            name: r.name.clone(),
            host: r.host.clone(),
            trust: r.trust,
            profile: r.profile,
            accept: r.accept,
            root: r.root.clone(),
            prefix: r.prefix.clone(),
            arch: r.arch.clone(),
            os: r.os.clone(),
            cores: r.cores,
            mem_mib: r.mem_mib,
            disk_free_gb: r.disk_free_gb,
            podman: r.podman.clone(),
            linger: r.linger,
            landlock_abi: r.landlock_abi,
            features: r.features.clone(),
            speed: r.speed,
            state,
            strikes,
            last_strike,
            jobs,
            checked,
            reserve_mib: r.reserve_mib,
            no_room: (jobs == 0)
                .then(|| {
                    let available = available.or(r.mem_available_mib)?;
                    no_room(&r.name, r.profile, r.reserve_mib, available)
                })
                .flatten(),
            stale_bundle: self.stale_bundle(&r.name),
            // the queue knows the link, not the registry: the `runners/list` handler fills it in
            link: None,
        })
    }

    /// The runners, by name.
    pub async fn list(&self) -> Result<Vec<wire::Runner>, RegError> {
        let mut out = Vec::new();
        for r in self.cfg.store.list().await.map_err(failed)? {
            out.push(self.view(&r).await?);
        }
        // this machine's own runner is the hub's machine, `local`: shown once, by the machine list, never as a row of
        // the registered runners
        Ok(out)
    }

    /// NAME's health check now: a Mac's toolchains installed again (any new pin), linked again when its link is gone,
    /// then the queue's check at its next tick. While the runner's bundle is being copied it answers at once with where
    /// the copy stands, without the lock: the copy holds the runner's sessions, so a check could do nothing there, and
    /// only `upgrade` (which changes the bundle too) waits for it.
    pub async fn check(&self, name: &str) -> Result<wire::Runner, RegError> {
        if self.copy_state(name).is_some() {
            let rec = self.record(name).await?;
            return self.view(&rec).await;
        }
        let _g = self.busy.lock().await;
        let rec = self.record(name).await?;
        // the sessions are free for one command only while serve isn't running on them (a Mac's attempts outlive
        // the link); the probe at the new link reads the toolchains
        let tools = rec.os.starts_with("macos") && !(self.cfg.toolchains)().is_empty();
        if tools {
            if let Some(old) = self.cfg.queue.session(name).await.map_err(owner)? {
                old.close().await;
            }
            let cfg = self.base_cfg(&rec.name, &rec.host);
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
    pub async fn bench(&self, name: &str) -> Result<wire::Runner, RegError> {
        let _g = self.busy.lock().await;
        let mut rec = self.record(name).await?;
        let img = rec.image.clone().ok_or_else(|| {
            refused(format!(
                "{name} has no image to bench in: set runners.image, then add it again"
            ))
        })?;
        // the sessions are free for one command only while serve isn't running on them
        if let Some(old) = self.cfg.queue.session(name).await.map_err(owner)? {
            old.close().await;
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

    /// NAME's trust, profile or accept changed; a new profile starts `serve` again.
    pub async fn set(&self, p: wire::SetParams) -> Result<wire::Runner, RegError> {
        let _g = self.busy.lock().await;
        let mut rec = self.record(p.name.as_str()).await?;
        let profile = p.profile.unwrap_or(rec.profile);
        // a new profile without a reserve takes the profile's own
        let reserve = match (p.reserve_mib, profile == rec.profile) {
            (Some(n), _) => Some(n),
            (None, true) => rec.reserve_mib,
            (None, false) => None,
        };
        check_reserve(profile, reserve)?;
        // the island stays until it is set again; empty removes it (`serve` checks it at its start)
        let island = match &p.island {
            Some(cpus) if cpus.is_empty() => None,
            Some(cpus) => Some(cpus.to_string()),
            None => rec.island.clone(),
        };
        let io_pct = io_pct_after(rec.io_pct, p.io_pct);
        let new_profile = profile != rec.profile
            || reserve != rec.reserve_mib
            || island != rec.island
            || io_pct != rec.io_pct;
        rec.trust = p.trust.unwrap_or(rec.trust);
        rec.profile = profile;
        rec.reserve_mib = reserve;
        rec.io_pct = io_pct;
        rec.island = island;
        rec.accept = p.accept.unwrap_or(rec.accept);
        self.cfg.store.put(&rec).await.map_err(failed)?;
        self.cfg
            .queue
            .set_runner(
                &rec.name,
                forseti_trust(rec.trust),
                forseti_accept(rec.accept),
            )
            .await
            .map_err(owner)?;
        if new_profile {
            self.connect(&rec).await?;
        }
        self.view(&rec).await
    }

    /// FEATURE allowed (or not) on runner NAME for the jobs of a project; `serve` starts again with it.
    pub async fn feature(&self, p: wire::FeatureParams) -> Result<wire::Runner, RegError> {
        // this machine is the runner `local`: its opt-ins are the queue's, kept in `runtime.db`, with no record
        if p.name.as_str() == super::queue::LOCAL {
            let mut enabled = self.cfg.queue.local_features().await.map_err(owner)?;
            set_feature(
                &mut enabled,
                Trust::Mine,
                p.project.as_str(),
                p.feature.as_str(),
                p.on,
            )?;
            if let Some(f) = Feature::parse(p.feature.as_str()) {
                self.cfg
                    .queue
                    .set_local_feature(&ProjectId::from(p.project.as_str()), f, p.on)
                    .await
                    .map_err(owner)?;
            }
            return self.view(&self.local_record().await?).await;
        }
        let _g = self.busy.lock().await;
        let mut rec = self.record(p.name.as_str()).await?;
        set_feature(
            &mut rec.enabled,
            rec.trust,
            p.project.as_str(),
            p.feature.as_str(),
            p.on,
        )?;
        self.cfg.store.put(&rec).await.map_err(failed)?;
        self.connect(&rec).await?;
        self.view(&rec).await
    }

    /// NAME back in rotation, with no strikes.
    pub async fn unbench(&self, name: &str) -> Result<wire::Runner, RegError> {
        let _g = self.busy.lock().await;
        let rec = self.record(name).await?;
        self.cfg.queue.unbench(name).await.map_err(owner)?;
        self.view(&rec).await
    }

    /// NAME removed: our units, slices and containers there stopped, its folder deleted, its link and record gone.
    /// Refused while a job is on it.
    pub async fn remove(&self, name: &str) -> Result<(), RegError> {
        let _g = self.busy.lock().await;
        let rec = self.record(name).await?;
        let session = self.cfg.queue.session(name).await.map_err(owner)?;
        self.cfg
            .queue
            .remove_runner(name)
            .await
            .map_err(|e| refused(e.message()))?;
        if let Some(s) = session {
            s.close().await;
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
        self.cfg.store.remove(name).await.map_err(failed)
    }
}

/// Ends runner NAME's upgrade drain when the upgrade ends, however it ends (its answer, an error, or the call dropped).
struct UpgradeEnds<'a> {
    q: &'a Queue,
    name: &'a str,
}

impl Drop for UpgradeEnds<'_> {
    fn drop(&mut self) {
        self.q.upgrade_done(self.name);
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

fn host_facts(f: &sleipnir::proto::Facts) -> HostFacts {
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

#[cfg(test)]
mod tests {
    use super::*;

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

    // [D] pure: a record kept before the allowances existed has none; each allowance becomes its `serve` flag
    #[test]
    fn the_accounts_allowances_reach_serve() {
        let mut r: Record = serde_json::from_value(serde_json::json!({
            "name": "m", "host": "h", "trust": "mine", "profile": "dedicated", "accept": "all", "root": "/r",
            "prefix": "drgnx-", "bundle": "b", "arch": "aarch64", "os": "macos 15.6", "cores": 10, "mem_mib": 1,
            "disk_free_gb": 1, "podman": "", "linger": true, "landlock_abi": 0
        }))
        .unwrap();
        assert!(serve_flags(&r).is_empty());
        r.allow_admin = true;
        assert_eq!(serve_flags(&r), ["--allow-admin"]);
        r.allow_own_account = true;
        assert_eq!(serve_flags(&r), ["--allow-own-account", "--allow-admin"]);
        r.reserve_mib = Some(2048);
        assert_eq!(
            serve_flags(&r),
            [
                "--allow-own-account",
                "--allow-admin",
                "--reserve-mib",
                "2048"
            ]
        );
        // the IO limit reaches `serve` too (Task 23: the desktop's 35)
        r.io_pct = Some(35);
        assert_eq!(
            serve_flags(&r)[4..],
            ["--io-pct".to_string(), "35".to_string()]
        );
        r.io_pct = None;
        // the timing island reaches `serve` at every start
        r.island = Some("0-5,12-17".into());
        assert_eq!(
            serve_flags(&r)[4..],
            ["--island".to_string(), "0-5,12-17".to_string()]
        );
        // the opt-ins reach `serve` too, one flag per project and feature
        r.enabled = [(Feature::Render, ProjectId::from("drgnx"))].into();
        assert_eq!(
            serve_flags(&r)[6..],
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

    // [D] pure: a reserve is a workstation's, of at least 1024 MiB; anything else is refused at add and set
    #[test]
    fn a_reserve_below_1024_or_off_a_workstation_is_refused() {
        assert!(check_reserve(Profile::Workstation, Some(1024)).is_ok());
        assert!(check_reserve(Profile::Workstation, None).is_ok());
        assert!(check_reserve(Profile::Dedicated, None).is_ok());
        for (p, n) in [
            (Profile::Workstation, 1023),
            (Profile::Workstation, 0),
            (Profile::Dedicated, 2048),
        ] {
            assert!(
                matches!(check_reserve(p, Some(n)), Err(RegError::Refused(_))),
                "{p:?} {n}"
            );
        }
    }

    // [D] pure: a runner whose floor and reserve leave no memory for jobs says so with the numbers and both ways out
    // (dedicated, or a smaller reserve and what it would leave); one with room says nothing; a dedicated runner under
    // its floor says only that
    #[test]
    fn no_room_for_jobs_is_said_with_the_numbers_and_the_ways_out() {
        // the CI Mac of round 17: 5376 MiB available, a workstation's 4096 + 1536
        let m = no_room("mac", Profile::Workstation, None, 5376).unwrap();
        for want in [
            "5376 MiB",
            "4096 MiB",
            "1536 MiB",
            "-256 MiB",
            "drgnx runner profile mac dedicated",
            "drgnx runner profile mac workstation --reserve-mib 1024",
            "--reserve-mib",
            "2816 MiB",
        ] {
            assert!(m.contains(want), "{want}: {m}");
        }
        assert_eq!(no_room("mac", Profile::Workstation, None, 16000), None);
        assert_eq!(no_room("mac", Profile::Workstation, Some(1024), 5376), None);
        // 0 is a runner that couldn't read its memory: nothing is said from a read error
        assert_eq!(no_room("mac", Profile::Workstation, None, 0), None);
        let d = no_room("box", Profile::Dedicated, None, 1500).unwrap();
        assert!(
            d.contains("2048 MiB") && !d.contains("--reserve-mib"),
            "{d}"
        );
    }

    // [D] pure
    #[test]
    fn quoting_keeps_a_word_one_word() {
        assert_eq!(quote("a b"), "'a b'");
        assert_eq!(quote("it's"), r"'it'\''s'");
    }

    use super::super::link::tests::Held;
    use super::super::local::{Admission, LocalRunner};
    use super::super::queue::QueueCfg;
    use super::super::transport::{Channel, Reader};

    /// The queue's clock in these rows (seconds since the epoch).
    const NOW: u64 = 1_000_000;

    /// A transport to one runner whose sessions take places in a budget of three, as `OpensshTransport` does (a second
    /// `open` while they are held is refused the same way), and whose control channel is a `serve` played here
    /// ([`fake_serve`]).
    struct Budgeted {
        budget: Arc<tokio::sync::Semaphore>,
        /// Each command it opened, in order (`serve`'s argv, or `sh -c SCRIPT`).
        opened: Arc<Mutex<Vec<Vec<String>>>>,
        /// What every `sh -c` prints before it fails (exit 1); none: each one passes. A test may change it meanwhile.
        sh_fail: Arc<Mutex<Option<String>>>,
        /// Each copy's `sh -c` answers only once it takes a place here (a copy that is still running): none: at once. A
        /// question of a part's size (`wc -c`) is no copy: it answers at once.
        gate: Option<Arc<tokio::sync::Semaphore>>,
        /// The size of every `.part` file the runner holds, as its `wc -c` answers (none: no part).
        part: Arc<Mutex<Option<u64>>>,
        /// Each `sh -c`'s script and the bytes of its input, in order.
        inputs: Arc<Mutex<Vec<(String, usize)>>>,
    }

    impl Transport for Budgeted {
        fn open<'a>(&'a self, r: &'a RunnerCfg) -> BoxFuture<'a, Result<Channels, LinkError>> {
            Box::pin(async move {
                let mut p = self.budget.clone().try_acquire_many_owned(3).map_err(|_| {
                    LinkError::Refused(format!("{}'s sessions are open already", r.name))
                })?;
                saman::lock(&self.opened).push(r.remote.control.clone());
                let (p1, p2) = (p.split(1).unwrap(), p.split(1).unwrap());
                let (hub_tx, mut serve_rx) = tokio::io::duplex(1 << 16);
                let (mut serve_tx, hub_rx) = tokio::io::duplex(1 << 16);
                if r.remote.control.first().is_some_and(|c| c == "sh") {
                    // a shell: it reads its input to the end, then prints its exit code as `wrapped` has it print
                    let fail = saman::lock(&self.sh_fail).clone();
                    let script = r.remote.control.get(2).cloned().unwrap_or_default();
                    let size = script.contains("wc -c");
                    let gate = self.gate.clone().filter(|_| !size);
                    let part = *saman::lock(&self.part);
                    let inputs = self.inputs.clone();
                    drop(crate::clock::spawn("test:sh", async move {
                        let mut input = vec![];
                        annall::done(serve_rx.read_to_end(&mut input).await, "test sh");
                        saman::lock(&inputs).push((script, input.len()));
                        if let Some(g) = gate {
                            annall::done(g.acquire().await.map(|p| p.forget()), "test sh gate");
                        }
                        let text = match fail {
                            Some(why) => format!("{why}\n{EXIT}1\n"),
                            None if size => format!("{}\n{EXIT}0\n", part.unwrap_or(0)),
                            None => format!("\n{EXIT}0\n"),
                        };
                        annall::done(serve_tx.write_all(text.as_bytes()).await, "test sh");
                        annall::done(serve_tx.shutdown().await, "test sh");
                    }));
                } else {
                    drop(crate::clock::spawn(
                        "test:serve",
                        fake_serve(serve_rx, serve_tx),
                    ));
                }
                let bulk = |p| {
                    Channel::new(
                        Box::new(tokio::io::sink()),
                        Box::new(Held::new(tokio::io::empty(), p)),
                    )
                };
                Ok(Channels {
                    control: Channel::new(Box::new(hub_tx), Box::new(Held::new(hub_rx, p1))),
                    bulk_in: bulk(p2),
                    bulk_out: bulk(p),
                })
            })
        }
        fn round_trip<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Duration, LinkError>> {
            Box::pin(async { Err(LinkError::Lost) })
        }
        fn replace_master<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<(), LinkError>> {
            Box::pin(async { Ok(()) })
        }
        fn stop<'a>(&'a self, _: &'a str) -> BoxFuture<'a, ()> {
            Box::pin(async {})
        }
    }

    /// `serve` as the hub sees it, until the hub's end closes: `hello` answered `hello-ok`, the hub's `ping` a `pong`
    /// with the hub's own time (its clock), a
    /// `probe` with a host that passes the contract, an offer admitted, and a started attempt run to a pass.
    async fn fake_serve(rx: tokio::io::DuplexStream, mut tx: tokio::io::DuplexStream) {
        let mut rx = BufReader::new(Box::new(rx) as Reader);
        while let Ok(Some(f)) = link::read_frame(&mut rx).await {
            let answers = match f {
                Frame::Hello { hub_id, .. } => vec![Frame::HelloOk {
                    version: PROTO_VERSION,
                    bundle: String::new(),
                    hub_id,
                    runner_id: String::new(),
                    boot_id: String::new(),
                    linger: true,
                    attempts: vec![],
                    missing: vec![],
                }],
                // its clock is the hub's
                Frame::Ping { at, ms } => vec![Frame::Pong {
                    at,
                    ms,
                    now_ms: ms,
                    slow: None,
                }],
                Frame::Probe => vec![Frame::ProbeResult {
                    facts: Some(sleipnir::proto::Facts {
                        disk_free_gb: 100,
                        ..Default::default()
                    }),
                    missing: vec![],
                    limits: None,
                    features: vec![],
                    mem_available_mib: 8192,
                }],
                Frame::Offer { r, .. } => vec![Frame::Admit {
                    r,
                    grant: forseti::Grant {
                        cores: 1,
                        mem_cap_mib: 256,
                        reserve_mib: 64,
                    },
                }],
                Frame::Start { r, .. } => vec![
                    Frame::Started {
                        r: r.clone(),
                        unit: "u".into(),
                        at: NOW,
                    },
                    Frame::Finished {
                        r,
                        result: serde_json::json!({"verdict": "Pass"}),
                    },
                ],
                _ => vec![],
            };
            for f in answers {
                let mut w = FrameWriter::new(Vec::new());
                w.write(&f).unwrap();
                if tx.write_all(&w.into_inner()).await.is_err() {
                    return;
                }
            }
        }
    }

    /// A registry over [`Budgeted`] with runner `r1` recorded (not linked yet), its queue fed by its links' events.
    struct Rig {
        reg: Registry,
        q: crate::runners::queue::TestQueue,
        rec: Record,
        store: Arc<MemStore>,
        opened: Arc<Mutex<Vec<Vec<String>>>>,
        /// The transport's [`Budgeted::sh_fail`], [`Budgeted::part`] and [`Budgeted::inputs`].
        sh_fail: Arc<Mutex<Option<String>>>,
        part: Arc<Mutex<Option<u64>>>,
        inputs: Arc<Mutex<Vec<(String, usize)>>>,
        _pump: crate::clock::Spawned<()>,
        _dir: tempfile::TempDir,
    }

    async fn rig(b: &saman::Blocking) -> Rig {
        rig_with(b, None, None).await
    }

    /// [`rig`] with the hub's bundle for x86_64 holding SLEIPNIR (none: no bundle), and every `sh -c` on the runner
    /// failing with SH_FAIL.
    async fn rig_with(b: &saman::Blocking, sleipnir: Option<&[u8]>, sh_fail: Option<&str>) -> Rig {
        rig_gated(b, sleipnir, sh_fail, None).await
    }

    /// [`rig_with`], every `sh -c` answering only once GATE has a place for it (a copy that takes its time).
    async fn rig_gated(
        b2: &saman::Blocking,
        sleipnir: Option<&[u8]>,
        sh_fail: Option<&str>,
        gate: Option<Arc<tokio::sync::Semaphore>>,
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
        let (q, mut links) = Queue::for_test(
            b2,
            QueueCfg {
                hub_id: "h".into(),
                exec_root: dir.path().join("exec"),
                local,
                store: dir.path().join("jobs.db"),
            },
        );
        // the registry asks the owner thread, which holds every message until its restore has run
        q.restore_owned(crate::runners::queue::Kept::default(), Default::default())
            .await
            .unwrap();
        let fed = q.clone();
        let pump = crate::clock::spawn("test:links", async move {
            while let Some(ev) = links.recv().await {
                fed.on_link(ev, NOW);
            }
        });
        let rec: Record = serde_json::from_value(serde_json::json!({
            "name": "r1", "host": "h", "trust": "mine", "profile": "dedicated", "accept": "all", "root": "/r",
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
        let reg = Registry::new(Cfg {
            transport: Arc::new(Budgeted {
                budget: Arc::new(tokio::sync::Semaphore::new(3)),
                opened: opened.clone(),
                sh_fail: sh_fail.clone(),
                gate,
                part: part.clone(),
                inputs: inputs.clone(),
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
        Rig {
            reg,
            q,
            rec,
            store,
            opened,
            sh_fail,
            part,
            inputs,
            _pump: pump,
            _dir: dir,
        }
    }

    /// The hub's x86_64 bundle under BUNDLES, its `sleipnir` holding BYTES.
    fn hub_bundle(b: &saman::Blocking, bundles: &std::path::Path, bytes: &[u8]) {
        eitri::fs::create_dir_all(b, bundles.join("x86_64")).unwrap();
        eitri::replace_file(b, &bundles.join("x86_64/sleipnir"), bytes).unwrap();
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
                    (after.profile, after.io_pct, after.enabled.clone()),
                    (rec.profile, rec.io_pct, rec.enabled.clone()),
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
        let r = rig_gated(b, Some(&sleipnir[..]), None, Some(gate)).await;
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

    /// START (the hub's start task) polled, a count of executor turns and never a clock, until the copy has opened its
    /// N-th copy command (each holds the runner's sessions until its gate place comes; a part's size question is none).
    async fn until_copy_command<S: std::future::Future<Output = ()> + Unpin>(
        start: &mut S,
        r: &Rig,
        n: usize,
    ) {
        for _ in 0..10_000 {
            if saman::lock(&r.opened)
                .iter()
                .filter(|c| c[0] == "sh" && !c[2].contains("wc -c"))
                .count()
                >= n
            {
                return;
            }
            tokio::select! {
                biased;
                () = &mut *start => panic!("the start ended before its copy command {n} opened"),
                () = tokio::task::yield_now() => {}
            }
        }
        panic!("the start's copy command {n} never opened");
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
                    "copying the bundle (1 of 3, 0 MB of 4 MB)"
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
                    "copying the bundle (2 of 3, 2 MB of 4 MB)"
                );
                assert_eq!(
                    state(&r.reg).await,
                    row.state.text(),
                    "the list says it too"
                );
                // the copy ends: the start ends, the copy is recorded and the state is the link's own
                gate.add_permits(100);
                for _ in 0..20_000 {
                    tokio::select! {
                        biased;
                        () = &mut start => break,
                        () = tokio::task::yield_now() => {}
                    }
                }
                assert_eq!(
                    stored(&r).await.bundle,
                    bundle_version(&vec![7u8; 2_000_000]),
                    "the start's copy was recorded"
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

    // [D]: only `upgrade` waits for the copy (it changes the bundle, as the copy does); and a start that ends however
    // it ends (here: dropped) leaves no copy state behind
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
            assert!(
                !state(&r.reg).await.starts_with("copying"),
                "the dropped start left its copy state: {}",
                state(&r.reg).await
            );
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
            r.reg.cfg.bundle_foreign = Some(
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
    /// runs on those ticks; a bound, never a wait on time).
    async fn until_ready(q: &Queue) {
        for _ in 0..10_000 {
            if q.runner_on_owner("r1").is_some_and(|r| r.state.is_ready()) {
                return;
            }
            q.tick(NOW);
            tokio::task::yield_now().await;
        }
        panic!("r1 is not ready: {:?}", q.runner_on_owner("r1"));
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

    // [D] (the org hub's step 9, 2026-11-28): this machine is the runner `local`: `runner feature local build-net on
    // --project P` lets it build P's images, and off takes that back; no runner record is made for it
    #[test]
    fn runner_feature_local_switches_this_machines_build_net_per_project() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let r = rig(b).await;
                let p = |on: bool| -> wire::FeatureParams {
                    serde_json::from_value(serde_json::json!(
                        {"name": "local", "project": "drgnx", "feature": "build-net", "on": on}
                    ))
                    .unwrap()
                };
                let row = r.reg.feature(p(true)).await;
                assert!(row.is_ok(), "{row:?}");
                let row = row.unwrap();
                assert_eq!(row.name, "local");
                assert!(
                    row.features.contains(&"drgnx:build-net".to_string()),
                    "{row:?}"
                );
                let drgnx = ProjectId::from("drgnx");
                assert!(r.q.local_feature_on_owner(&drgnx, Feature::BuildNet));
                assert!(!r.q.local_feature_on_owner(&ProjectId::from("other"), Feature::BuildNet));
                assert_eq!(
                    r.store.list().await.unwrap().len(),
                    1,
                    "no record for local"
                );
                r.reg.feature(p(false)).await.unwrap();
                assert!(!r.q.local_feature_on_owner(&drgnx, Feature::BuildNet));
            })
        })
        .unwrap();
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
                for _ in 0..10_000 {
                    // the probe's answer, the clock and the canary's pass come back through the pump; the next tick judges
                    r.q.tick(NOW + 1);
                    if r.reg.list().await.unwrap()[0].checked == Some((NOW + 1) as f64) {
                        return;
                    }
                    tokio::task::yield_now().await;
                }
                panic!(
                    "the list's checked time after a passing check: {:?}",
                    r.reg.list().await.unwrap()[0].checked
                );
            })
        })
        .unwrap();
    }
}
