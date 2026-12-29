//! The frames: what the hub and a runner say to each other (`docs/develop/sleipnir.md`, "The protocol").

use forseti::{Expected, Grant, JobSpec, Priority, WaitReason};
use secrecy::{ExposeSecret, SecretString};
use serde::de::Error as _;
use serde::ser::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::cell::Cell;
use std::fmt;

/// An attempt's nonce: 16 random bytes the hub makes when it places the attempt. Every frame about the attempt carries
/// it, so a frame from an older attempt, or about an attempt the hub never gave that runner, never counts. It reads
/// and writes as 32 hex digits; `Debug` shows only the first 8.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Nonce(pub [u8; 16]);

impl Nonce {
    /// The 32 hex digits.
    pub fn hex(&self) -> String {
        hex(&self.0)
    }

    /// The nonce written as HEX (exactly 32 hex digits).
    pub fn from_hex(text: &str) -> Option<Nonce> {
        from_hex::<16>(text).map(Nonce)
    }
}

impl fmt::Debug for Nonce {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Nonce({})", &self.hex()[..8])
    }
}

impl Serialize for Nonce {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.hex())
    }
}

impl<'de> Deserialize<'de> for Nonce {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Nonce, D::Error> {
        let s = String::deserialize(d)?;
        Nonce::from_hex(&s).ok_or_else(|| D::Error::custom("a nonce is 32 hex digits"))
    }
}

/// A sha256, written as 64 hex digits.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Sha256(pub [u8; 32]);

impl fmt::Debug for Sha256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sha256({})", &hex(&self.0)[..12])
    }
}

impl Serialize for Sha256 {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&hex(&self.0))
    }
}

impl<'de> Deserialize<'de> for Sha256 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Sha256, D::Error> {
        let s = String::deserialize(d)?;
        from_hex::<32>(&s)
            .map(Sha256)
            .ok_or_else(|| D::Error::custom("a sha256 is 64 hex digits"))
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn from_hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    let t = text.as_bytes();
    if t.len() != 2 * N {
        return None;
    }
    let digit = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let mut out = [0u8; N];
    for (i, o) in out.iter_mut().enumerate() {
        *o = digit(t[2 * i])? << 4 | digit(t[2 * i + 1])?;
    }
    Some(out)
}

/// Which attempt of which job a frame is about. Every job frame carries one, nonce included: a job frame without it
/// does not parse.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct JobRef {
    pub job: String,
    pub attempt: u32,
    pub nonce: Nonce,
}

impl JobRef {
    /// The attempt's run id, `<job>_<attempt>`: the one name of its slice and its container, apart from every other
    /// attempt of its job.
    pub fn run_id(&self) -> String {
        format!("{}_{}", self.job, self.attempt)
    }
}

/// The job and the attempt of run id ID ([`JobRef::run_id`]); none for a name that is not one.
pub fn run_id_parts(id: &str) -> Option<(&str, u32)> {
    let (job, n) = id.rsplit_once('_')?;
    Some((job, n.parse().ok()?))
}

/// An attempt as the runner finds it in its folder.
/// Why a debug stream ended (`stream-close`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum StreamEnd {
    /// The adapter closed its connection: it ended.
    AdapterEnded,
    /// The attempt ended.
    AttemptEnded,
    /// The hub ended the debug session.
    HubClosed,
    /// The runner has no such attempt.
    NoAttempt,
    /// The attempt is not a debug job.
    NotDebug,
    /// The attempt has a stream already.
    Busy,
    /// A data frame was out of order, or came before the stream was joined.
    Protocol { what: String },
    /// A read or a write of one half failed.
    Io { error: String },
    /// A reason that a newer peer names.
    #[serde(other)]
    Unknown,
}

impl std::fmt::Display for StreamEnd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StreamEnd::AdapterEnded => f.write_str("the debug adapter ended"),
            StreamEnd::AttemptEnded => f.write_str("the job ended"),
            StreamEnd::HubClosed => f.write_str("the hub ended the debug session"),
            StreamEnd::NoAttempt => f.write_str("the runner has no such attempt"),
            StreamEnd::NotDebug => f.write_str("the job is not a debug job"),
            StreamEnd::Busy => f.write_str("the job has a debug stream already"),
            StreamEnd::Protocol { what } => write!(f, "a bad frame: {what}"),
            StreamEnd::Io { error } => write!(f, "the stream failed: {error}"),
            StreamEnd::Unknown => f.write_str("a reason this version does not know"),
        }
    }
}

/// An attempt as the runner finds it in its folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AttemptState {
    /// Its unit runs.
    Running,
    /// Its `result.json` is written.
    Finished,
    /// Neither: its unit is gone without a result.
    Lost,
    /// A state a newer runner names.
    #[serde(other)]
    Unknown,
}

/// One attempt in the runner's `hello-ok`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptInfo {
    pub r: JobRef,
    pub state: AttemptState,
    /// How many bytes of its log the runner holds.
    #[serde(default)]
    pub log_offset: u64,
    /// Set while the runner holds the attempt frozen (its cgroup freezer): the runner's own fact of it, read from the
    /// marks in the attempt's folder. The hub's phase follows it (`Reattached`); nothing else tells the hub again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frozen: Option<FrozenInfo>,
}

/// Why and how a runner holds an attempt frozen ([`AttemptInfo::frozen`]): the figures of [`Frame::Froze`], and what is
/// left of its time box.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrozenInfo {
    /// Who paused it (`jobs pause`); none: the runner's controller froze it.
    #[serde(default)]
    pub by: Option<String>,
    #[serde(default)]
    pub need_mib: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<forseti::control::Signal>,
    #[serde(default)]
    pub pct: u32,
    #[serde(default)]
    pub since_ms: u64,
    /// Seconds of its time box left, as at the report.
    #[serde(default)]
    pub box_left_s: u64,
    /// A freeze for the disk: the disk work of the attempt then, MB/s; none: another freeze, or it was not measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_mbs: Option<u64>,
}

/// One artifact a runner holds, in its `inventory`: the project it was built for, its key, its variant (artifact
/// placement spec §9.1), its kind, the content digest of what it holds and its size. The project is part of its
/// identity: the hub never lets one project's artifact serve another's job.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Held {
    pub project: String,
    pub key: String,
    pub variant: forseti::artifact::Variant,
    pub kind: String,
    pub digest: String,
    #[serde(default)]
    pub bytes: u64,
}

/// What a host is, once it meets the runner contract (`linux::probe::contract`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Facts {
    pub arch: String,
    pub os: String,
    pub cores: u32,
    pub mem_mib: u64,
    pub disk_free_gb: u64,
    pub podman_version: String,
    pub linger: bool,
    pub landlock_abi: u32,
    pub graphical: bool,
    pub battery: bool,
    pub swap_max_settable: bool,
    /// systemd writes `AllowedCPUs` into our slices' `cpuset.cpus`; when false the executor writes the delegated files
    /// itself (`linux::probe::Probe::cpuset_by_systemd`).
    pub cpuset_by_systemd: bool,
    /// The host's interfaces (runner networking design §4.3), read when the host is probed; empty where the host cannot
    /// say (a Mac).
    pub net: Vec<super::net::NetFact>,
    /// What the pool's file system can do for a second build folder: clone, overlay ([`forseti::share`]).
    pub share: forseti::share::ShareFacts,
    /// The machine facts that a traced stage may name (recorded keys): `kernel`, `cpu`, `memory`, `gpu`, in the text the
    /// recording uses. Empty: none read (a host that cannot trace, a Mac).
    #[serde(default)]
    pub key_facts: std::collections::BTreeMap<String, String>,
    /// Whether the host can make a per-unit view (a mount namespace for each test process): a probe of `drgnx-view`.
    /// False: an output-keyed stage uses the tree key only on this runner.
    pub view: bool,
    /// The sha256 of the `drgnx-view` program of the runner's bundle: it is in the scheme of every output key, so a
    /// different wrapper misses every old record. Empty: the runner has none.
    pub view_digest: String,
}

/// What the stage tells the runner about its output keys (`units-ask`): the commands and names the runner needs, with no
/// project logic in it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputSpec {
    /// The stage's `build` argv: phase A of the attempt.
    pub build: Vec<String>,
    /// The preset's command that lists the programs of the build as `UNIT<TAB>KIND<TAB>PATH` lines.
    pub executables: Vec<String>,
    /// The environment variable that puts the view program in front of each test process (the runner's architecture is
    /// resolved by the hub), or none.
    pub view_hook_env: Option<String>,
    /// The arguments of a test listing: the view program runs the program with no view.
    pub view_skip_args: Vec<String>,
    /// The folder in the container where the programs' listing leaves what the run step reads. The runner removes it
    /// before the build, so a run never reads the lists of another attempt.
    #[serde(default)]
    pub lists: Option<String>,
}

/// Which answer of the units round trip a `units` frame is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UnitsPhase {
    /// The listing, before the job (as before).
    #[default]
    Listed,
    /// The programs of the build, after phase A.
    Built,
}

/// What a `units-plan` asks the runner to do before it runs the planned command.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Then {
    /// Run the stage's build, list and hash its programs, and answer `units` with `phase: built`.
    Build,
}

/// One file of the build with its digest: the runner hashes it, the hub keys it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramDigest {
    pub unit: String,
    pub kind: forseti::unitkey::ProgramKind,
    /// The path relative to the runner's output folder.
    pub path: String,
    pub sha256: String,
}

/// One thing the host lacks, and what the user runs there to fix it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Missing {
    pub what: String,
    pub fix: String,
    /// The tool that tells it did not answer in time (a `podman info` that took longer than its bound): the host is not
    /// known to lack it, so the hub reads it as unknown, never as a lack.
    #[serde(default)]
    pub late: bool,
}

/// One entry of an overlay manifest: a file with its mode, hash and size, or a deletion. Paths are raw bytes,
/// exactly as git gave them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "k", rename_all = "lowercase")]
pub enum ManifestEntry {
    File {
        path: Vec<u8>,
        mode: u32,
        sha256: Sha256,
        size: u64,
    },
    Deleted {
        path: Vec<u8>,
    },
}

/// A key's value inside a `key` frame. It has no `Clone`, its `Debug` never shows it, and it serializes only while the
/// frame codec writes a frame ([`super::FrameWriter`]): anywhere else serializing it fails, so it can't reach a log or
/// a file by way of serde. The value is zeroed when it is dropped.
pub struct KeyValue(SecretString);

impl KeyValue {
    pub fn new(value: SecretString) -> KeyValue {
        KeyValue(value)
    }

    /// The value, for the one place that hands it on (the job helper's socket).
    pub fn expose(&self) -> &str {
        self.0.expose_secret()
    }
}

impl fmt::Debug for KeyValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

impl PartialEq for KeyValue {
    fn eq(&self, other: &KeyValue) -> bool {
        self.expose() == other.expose()
    }
}

thread_local! {
    static CODEC_WRITES: Cell<bool> = const { Cell::new(false) };
}

/// While it lives, this thread's codec is writing a frame, and a [`KeyValue`] may serialize.
pub(super) struct CodecWrites(());

impl CodecWrites {
    pub(super) fn begin() -> CodecWrites {
        CODEC_WRITES.with(|c| c.set(true));
        CodecWrites(())
    }
}

impl Drop for CodecWrites {
    fn drop(&mut self) {
        CODEC_WRITES.with(|c| c.set(false));
    }
}

impl Serialize for KeyValue {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        if CODEC_WRITES.with(Cell::get) {
            s.serialize_str(self.expose())
        } else {
            Err(S::Error::custom(
                "a key's value is written only by the frame codec",
            ))
        }
    }
}

impl<'de> Deserialize<'de> for KeyValue {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<KeyValue, D::Error> {
        SecretString::deserialize(d).map(KeyValue)
    }
}

/// A blocking call of `serve` that runs now (serve frame loop design, item 5), as a `pong` names its oldest: what it
/// is (LABEL: `contract`, `launch`, `disk-report`...), the attempt it is for (`<job>.<attempt>`; none: the runner's
/// own), how long it has run on its class's thread (AGE_MS; 0: not started yet), how long it waited in its class's queue
/// before that (QUEUED_MS; so far, when not started), and its number in this `serve` (CALL: the hub warns once per call).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlowCall {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<String>,
    #[serde(default)]
    pub age_ms: u64,
    #[serde(default)]
    pub queued_ms: u64,
    #[serde(default)]
    pub call: u64,
}

/// A key the hub sends for a running attempt: never logged, sent only after `started`, and only where the runner's
/// trust allows it.
#[derive(PartialEq, Serialize, Deserialize)]
pub struct Key {
    pub r: JobRef,
    pub name: String,
    pub value: KeyValue,
}

impl fmt::Debug for Key {
    /// Which key and for which job, never the value.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Key")
            .field("r", &self.r)
            .field("name", &self.name)
            .field("value", &"<redacted>")
            .finish()
    }
}

/// A wait reason a newer peer may name differently: one this side can't read is `None`, never a frame that fails.
fn lenient<'de, D: Deserializer<'de>>(d: D) -> Result<Option<WaitReason>, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(v).ok())
}

/// One frame. On the wire each is one JSON line tagged by `t`; `log`, `blob` and `bundle` are followed by their bytes
/// as one length-prefixed binary chunk ([`super::codec`]). Fields a side doesn't know are ignored, fields it misses
/// take their defaults, and a `t` it doesn't know reads as [`Frame::Unknown`].
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "kebab-case")]
pub enum Frame {
    // ---- connection
    /// hub → runner, first on a new channel.
    Hello { version: u32, hub_id: String },
    /// runner → hub, before its `hello-ok`: the start of its `serve` comes to STEP (words for a person: it waits for the
    /// `serve` before it, it reads the disk register). A start may take longer than a silent link lives; this is no
    /// silence.
    Starting { step: String },
    /// runner → hub: who it is, whether its jobs outlive the link, its attempts, and what the contract finds missing
    /// (re-probed at every hello).
    HelloOk {
        version: u32,
        #[serde(default)]
        bundle: String,
        #[serde(default)]
        hub_id: String,
        #[serde(default)]
        runner_id: String,
        #[serde(default)]
        boot_id: String,
        #[serde(default)]
        linger: bool,
        #[serde(default)]
        attempts: Vec<AttemptInfo>,
        #[serde(default)]
        missing: Vec<Missing>,
        /// The most memory one job may hold here, MiB: the machine's one ceiling ([`forseti::ceiling::machine`]). The
        /// hub reads it as it is and computes no other.
        #[serde(default)]
        ceiling_mib: u64,
    },
    /// hub → runner, after its `hello-ok`: the attempts the hub holds on this runner (whole references, the nonce
    /// included). A running attempt this list does not name is held for its grace and then ended, never at once: the
    /// hub may only have lost its record (a restart), and the runner decides nothing about a result it may still send.
    Named {
        #[serde(default)]
        attempts: Vec<JobRef>,
    },
    /// hub → runner: read the host again.
    Probe,
    /// runner → hub.
    ProbeResult {
        #[serde(default)]
        facts: Option<Facts>,
        #[serde(default)]
        missing: Vec<Missing>,
        /// Why container jobs can't be capped here (`check_limits`), if they can't.
        #[serde(default)]
        limits: Option<String>,
        #[serde(default)]
        features: Vec<String>,
        /// The memory the machine has available now, MiB (0 when it can't be read): with the profile's floor and
        /// reserve, the hub tells a user whose machine leaves no room for jobs.
        mem_available_mib: u64,
    },
    /// runner → hub: the host's network changed (the kernel announced a change of a link, an address or a route): its
    /// interfaces now, the facts of `probe-result` again. Sent at the change only, never on an interval.
    NetChanged {
        #[serde(default)]
        net: Vec<super::net::NetFact>,
    },
    /// runner → hub, on every change of what the runner says of itself (never on a timer): the controller's state frame
    /// (its state with the reason, `free for jobs`, the mode, the role, the ceiling, what its jobs need, and the terms of
    /// `free for jobs`: the one place of every memory figure) and, beside it, what the controller does not own: the
    /// attempts it runs, the slots and images that make a start warm, the battery, and what its disk has for jobs. The hub
    /// replaces its copy whole and never changes it by a delta; it is a placement hint, and no permanent decision reads
    /// it. VERSION (the runner's start epoch, then a counter) only grows, over a restart of the runner too: the hub takes
    /// a `state` only if its version is newer than the last it took.
    State {
        #[serde(default)]
        version: forseti::attempt::Version,
        frame: forseti::control::StateFrame,
        #[serde(default)]
        running: Vec<JobRef>,
        #[serde(default)]
        slots: Vec<String>,
        #[serde(default)]
        images: Vec<String>,
        /// The machine runs on battery: a Mac that then goes quiet is asleep, not lost.
        #[serde(default)]
        on_battery: bool,
        /// What its disk has for jobs: the free space it measured and its stop floor.
        #[serde(default)]
        disk: Option<forseti::attempt::DiskRoom>,
    },

    // ---- placement
    /// runner → hub: the runner's controller is in `fill` and asks for a job that fits FREE_FOR_JOBS_MIB (its state's
    /// figure). A pull stands until the hub answers it with a `job`: the hub keeps it, and gives the first job of its
    /// order that fits when one arrives (no poll). VERSION is the `state` it goes with: the hub takes a pull only if its
    /// version is not older than the last state it took, and ends it at a `state` that is not `fill`.
    Pull {
        #[serde(default)]
        version: forseti::attempt::Version,
        free_for_jobs_mib: i64,
    },
    /// hub → runner: the job that answers a pull: its spec, its frozen input key and the estimate. The runner starts it
    /// (the controller asked for it).
    Job {
        r: JobRef,
        spec: Box<JobSpec>,
        priority: Priority,
        #[serde(default)]
        input_key: String,
        #[serde(default)]
        expected: Option<Expected>,
        /// The estimate of the job's key in the run mode the hub predicts (`forseti::estimate`): an input of the
        /// runner's controller, never a grant.
        est: forseti::estimate::KeyEstimate,
    },
    /// hub → runner, on change and after each `hello-ok`: whether a job waits that this runner could take by placement.
    /// While one does, the runner looks at its memory again each window.
    JobWaiting {
        #[serde(default)]
        yes: bool,
        /// The free disk, MiB, at which the first of the jobs that the hub holds off this runner for its disk starts
        /// (its need over its floor); none: no job waits for the disk here. The runner has no offer of such a job, so
        /// this is its reason to look at the disk again and to make that room.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        disk_mib: Option<u64>,
    },
    /// hub → runner, after each `hello-ok` and at every change, always before the offer that needs it: the whole set of the
    /// results that the jobs which did not end start from, also of builds that did not start. The runner keeps the last
    /// set, over a lost link too, and evicts nothing that is in it (docs/develop/forseti.md, "Results of builds").
    Results {
        #[serde(default)]
        needed: Vec<forseti::results::Name>,
    },
    /// runner → hub, after each `hello-ok` and at every change: the results that a job may start from there, whole, the
    /// oldest first. The hub replaces its copy with each frame and drops it with the link. A copy that is behind costs one
    /// refusal ([`WaitReason::ResultGone`]), never a wrong start.
    Held {
        #[serde(default)]
        results: Vec<forseti::results::HeldResult>,
    },
    /// runner → hub: the attempt is in (its folder and record are made), with the grant its job holds.
    Admit { r: JobRef, grant: Grant },
    /// runner → hub: the attempt could not start here, and why: a check that no pull can know (its output folders, its
    /// slot family, its disk, the lock). The hub holds that job off this runner until something there changes.
    Refuse {
        r: JobRef,
        why: String,
        #[serde(default, deserialize_with = "lenient")]
        reason: Option<WaitReason>,
    },

    /// hub → runner, after `hello-ok` and at every change: the user's live switches of the runner: BATTERY_OK lets jobs start
    /// on battery (false is the user's pause), and HEAVY_UNTIL (unix seconds) ends the laptop-only mode of a light runner
    /// (the hub's own machine; any other ignores it). The per-job ceiling is no switch: `serve` reads the machine's
    /// `max-job-mib` key from the `machine` frame.
    Rules {
        #[serde(default)]
        battery_ok: bool,
        #[serde(default)]
        heavy_until: Option<u64>,
    },

    /// hub → runner, before `hello` and at every change of the runner's role or of its machine keys of `jobs.sizing`:
    /// what the machine is for and the resolved sizing table. `serve` is the one reader of these keys (the ceiling, the
    /// reserves, the guard margin); the hub only resolves the layers and sends them. A runner that has none yet works
    /// with the defaults of a `shared` machine; the `hello-ok` carries the ceiling they give.
    Machine {
        role: forseti::MachineRole,
        sizing: Box<forseti::SizingSettings>,
    },

    /// runner → hub: the machine's ceiling changed (a new `machine` frame): MIB is the one figure of
    /// [`forseti::ceiling::machine`]; the `hello-ok`'s `ceiling_mib` is the first one.
    Ceiling { mib: u64 },

    // ---- sync
    /// hub → runner: what the attempt's inputs are: the commit of repository REPO (its mirror's id) and the overlay
    /// the runner's trust may get. The runner answers with a `sync-need`.
    SyncHave {
        r: JobRef,
        #[serde(default)]
        repo: String,
        #[serde(default)]
        input_key: String,
        commit: String,
        #[serde(default)]
        tree: String,
        #[serde(default)]
        manifest: Vec<ManifestEntry>,
    },
    /// runner → hub: the blobs it lacks, whether it lacks the commit, and the commits its mirror's refs hold (what a
    /// bundle leaves out). Sent for every `sync-have`, and again once an origin fetch or a bundle is in.
    SyncNeed {
        r: JobRef,
        #[serde(default)]
        blobs: Vec<Sha256>,
        #[serde(default)]
        commit: bool,
        #[serde(default)]
        refs: Vec<String>,
    },
    /// hub → runner: a blob's chunk at OFFSET of TOTAL bytes (its bytes follow); TOTAL 0 (an older hub): the bytes
    /// are the whole blob.
    Blob {
        r: JobRef,
        sha256: Sha256,
        #[serde(default)]
        offset: u64,
        #[serde(default)]
        total: u64,
        #[serde(skip)]
        bytes: Vec<u8>,
    },
    /// hub → runner: a bundle chunk at OFFSET of TOTAL (its bytes follow), each with the bundle's hash.
    Bundle {
        r: JobRef,
        id: String,
        offset: u64,
        #[serde(default)]
        total: u64,
        #[serde(default)]
        sha256: Option<Sha256>,
        #[serde(skip)]
        bytes: Vec<u8>,
    },
    /// hub → runner: fetch COMMIT from the project's origin; with CRED, through the deploy key or token of that name,
    /// sent just before in a `key` frame of the attempt's (held in memory for the fetch only).
    OriginFetch {
        r: JobRef,
        repo: String,
        url: String,
        commit: String,
        #[serde(default)]
        cred: Option<String>,
    },

    // ---- a job's run
    /// hub → runner: run the admitted attempt.
    Start {
        r: JobRef,
        #[serde(default)]
        image: Option<String>,
        /// Plain variables (never keys: those come as `key` frames).
        #[serde(default)]
        env: Vec<(String, String)>,
        #[serde(default)]
        net_hosts: Vec<String>,
        /// The project's `net` allow-list entries (`host:port`, `*.suffix:port`): the runner's own check of `net_hosts`
        /// (`sleipnir::net::check_launch_hosts`). An older hub sends none, and a pack job with `net_hosts` then
        /// refuses.
        #[serde(default)]
        net: Vec<String>,
        /// Names the job's proxy resolves to a fixed address instead of asking DNS (the hub's
        /// `sandbox.proxy-pinned-addresses`); an older hub sends none.
        #[serde(default)]
        pins: Vec<(String, std::net::IpAddr)>,
        /// The row parser (`sleipnir::jobs::parse::PARSERS`: `exit`, `regex:PATTERN`, `tap`, `junit`).
        #[serde(default)]
        parser: String,
    },
    /// hub → runner, before `start`: the attempt's stage keeps pass records per unit. At its start the runner runs
    /// ARGV (the stage's `[units]` command) in the attempt's image and mounts and answers with `units`; it then waits
    /// for `units-plan` before it runs the job. A runner that does not know this frame ignores it and runs the job
    /// whole.
    ///
    /// OUTPUT: the stage has output keys (`keys = "output"`): after the plan the runner may be asked to build first
    /// (`then`), and it lists and hashes the programs of the build (`docs/develop/sleipnir.md`, "The units round trip").
    /// None: a declared or traced stage, as before.
    UnitsAsk {
        r: JobRef,
        argv: Vec<String>,
        #[serde(default)]
        output: Option<OutputSpec>,
    },
    /// runner → hub: what the units command printed (TEXT), or why it could not run (ERR): the hub then runs the job
    /// whole with no cache. PHASE `built`: the second answer of an output-keyed stage, after the build: PROGRAMS are the
    /// files that the build made, each with its sha256, and NO_KEY the units that have a typed reason for no key.
    Units {
        r: JobRef,
        #[serde(default)]
        text: String,
        #[serde(default)]
        err: Option<String>,
        #[serde(default)]
        phase: UnitsPhase,
        #[serde(default)]
        programs: Vec<ProgramDigest>,
        #[serde(default)]
        no_key: Vec<(String, forseti::unitkey::Unkeyed)>,
    },
    /// hub → runner: the command to run in place of the job's own (the units without a pass record at their keys), or
    /// none: run the job as it is. SKIP: every unit has a record, so nothing runs and the attempt passes, with none of
    /// the job's row expectations (`min-ran`). THEN `build`: no tree key hit for every unit, so the runner runs the
    /// stage's build first and answers `units` again with `phase: built`; no `argv` runs yet. VIEWS: of an output-keyed
    /// stage, the resolved view of each unit that runs (the runner binds exactly these). WHY: the reason that the job
    /// makes no pass record, in words for its log.
    UnitsPlan {
        r: JobRef,
        #[serde(default)]
        why: Option<String>,
        #[serde(default)]
        argv: Option<Vec<String>>,
        #[serde(default)]
        skip: bool,
        #[serde(default)]
        then: Option<Then>,
        #[serde(default)]
        views: Vec<forseti::unitkey::UnitView>,
    },
    /// runner → hub: its unit runs.
    Started {
        r: JobRef,
        #[serde(default)]
        unit: String,
        #[serde(default)]
        at: u64,
    },
    /// runner → hub: the attempt's log from OFFSET (its bytes follow), read from the log file, never a pipe.
    Log {
        r: JobRef,
        offset: u64,
        /// The runner's clock (milliseconds since the epoch) when it read this chunk; 0 from an older runner.
        #[serde(default)]
        at_ms: u64,
        #[serde(skip)]
        bytes: Vec<u8>,
    },
    /// hub → runner: the hub's copy of the attempt's log now ends at UPTO (the runner's offsets). The ack of the log's
    /// flow control: the runner sends an attempt's log only while the bytes it sent past the last ack are under its
    /// window (`sleipnir::serve::outbox::CREDIT_WINDOW`), so a hub slow to read slows the logs and never its pings.
    Logged { r: JobRef, upto: u64 },
    /// hub → runner: join the debug adapter of this attempt. The runner answers on the same frames: `stream-data` and
    /// `stream-credit` when the adapter speaks or takes bytes, `stream-close` when there is none to join. One
    /// attempt has at most one stream. Only a runner with the feature word `debug-stream` gets one.
    StreamOpen { r: JobRef },
    /// Both ways: bytes of the stream (they follow) at OFFSET of this direction. Each direction counts from 0.
    StreamData {
        r: JobRef,
        offset: u64,
        #[serde(skip)]
        bytes: Vec<u8>,
    },
    /// Both ways: the receiver has passed on this direction's bytes up to UPTO. A sender has at most
    /// `sleipnir::serve::outbox::CREDIT_WINDOW` bytes past the last credit, so a slow reader stops the writer and
    /// never the link.
    StreamCredit { r: JobRef, upto: u64 },
    /// Both ways: the stream has ended. The receiver ends its halves and answers nothing.
    StreamClose { r: JobRef, why: StreamEnd },
    /// runner → hub, before `finished`: a piece of what the attempt gives back (`what`: `patch` or `outputs`, see
    /// `sync::returned`) at OFFSET of TOTAL bytes (its bytes follow), each with the whole's hash; the first piece also
    /// lists what was left out of it (path, why). TOTAL 0: nothing of that kind. `kept`: the whole is over its limit
    /// and stays on the runner, for a `fetch`.
    Returned {
        r: JobRef,
        what: String,
        offset: u64,
        total: u64,
        sha256: Sha256,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        left: Vec<(String, String)>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        kept: bool,
        #[serde(skip)]
        bytes: Vec<u8>,
    },
    /// hub → runner: the hub took BYTES of `returned` pieces off its queue (written, late or refused), so they are no
    /// longer on their way. The credit of the returned files: the runner sends their pieces only while the bytes on
    /// their way are under its window (`sleipnir::serve::outbox::RETURNED_WINDOW`), so a hub slow to write holds no more
    /// than that in memory for each runner. It is for the link, not for an attempt: a new link starts with the whole
    /// window.
    ReturnedTaken { bytes: u64 },
    /// runner → hub: a parsed test row.
    Row {
        r: JobRef,
        name: String,
        verdict: String,
    },
    /// runner → hub: how far the attempt's test run is (its reader is the stage's `progress`), at most once a second,
    /// the latest state each time.
    Tests {
        r: JobRef,
        #[serde(default)]
        progress: super::TestProgress,
    },
    /// runner → hub: the attempt's CPU use was above the guard's floor in the last minute's reading (CPU true). A
    /// runner that does not send it leaves the hub's quiet mark to the log and test facts.
    Active {
        r: JobRef,
        #[serde(default)]
        cpu: bool,
    },
    /// hub → runner: a key. Never logged ([`Frame::loggable`]).
    Key(Key),
    /// runner → hub: the job asked for key NAME.
    KeyUse {
        r: JobRef,
        name: String,
        #[serde(default)]
        at: u64,
    },
    /// runner → hub: the attempt's `result.json`, the only source of a verdict.
    Finished {
        r: JobRef,
        result: serde_json::Value,
    },
    /// hub → runner: stop the attempt. For a job with no attempt here (the runner refused its offer for room) it
    /// withdraws the refusal: the job was stopped, ended or placed elsewhere, and the runner's wait row for it goes.
    Cancel { r: JobRef },
    /// runner → hub: the runner's controller froze the attempt (the cgroup freezer, at once, with no round trip: a safety
    /// step) while the user is present, for the pressure SIGNAL at PCT percent; NEED_MIB is the job's need then, SINCE_MS
    /// the freeze's start (the runner's wall clock, ms). The hub's job store records it as a fact. The runner's controller
    /// thaws it ([`Frame::Thawed`]), or kills it past `freeze-max`. BOX_LEFT_S is what the attempt's time box has left:
    /// frozen time is not run time, so the hub's deadline for a frozen attempt is its clock plus `freeze-max` plus this.
    Froze {
        r: JobRef,
        #[serde(default)]
        need_mib: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signal: Option<forseti::control::Signal>,
        #[serde(default)]
        pct: u32,
        #[serde(default)]
        since_ms: u64,
        box_left_s: u64,
        /// Who paused it (`jobs pause`), when the freeze is the user's and not the controller's (the figures above are then
        /// 0): the answer to a `freeze` frame.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
        /// A freeze for the disk: the disk work of the attempt then, MB/s; none: another freeze, or it was not measured.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        disk_mbs: Option<u64>,
    },
    /// runner → hub: the runner's controller thawed the attempt it froze; it was frozen FROZEN_MS in all. Frozen time is
    /// not run time: the hub adds it to the attempt's time box.
    Thawed { r: JobRef, frozen_ms: u64 },
    /// hub → runner: freeze the attempt for BY (`jobs pause`): the cgroup freezer, as the controller's freeze is; the
    /// runner answers with `froze` and BY, and thaws it only for the hub's `thaw`. An attempt the runner does not hold
    /// running changes nothing. A runner that does not know this frame ignores it: the hub's job stays `running`.
    Freeze { r: JobRef, by: String },
    /// hub → runner: let the attempt the user paused (`jobs resume`) go on. The controller's own freezes are the runner's:
    /// a `thaw` for one of them changes nothing.
    Thaw { r: JobRef },
    /// hub → runner: the attempt counts with PRIORITY from now on (the highest of its own and of the jobs that wait for it),
    /// for the runner's order of what it pauses first and for the attempt's CPU and disk weights. Sent when it changes
    /// during the run and once on each new link; a frame for an attempt that ended changes nothing.
    Priority {
        r: JobRef,
        priority: forseti::Priority,
    },
    /// hub → runner, after a `hello-ok` listed the attempt: stream its log from LOG_OFFSET (where the hub's copy
    /// ends), then its `finished` when it ends. A new attempt streams from 0 without it.
    Attach {
        r: JobRef,
        #[serde(default)]
        log_offset: u64,
    },
    /// hub → runner: the hub has recorded the attempt's result, so its folder may go at the next cleanup.
    Done { r: JobRef },

    // ---- runner state
    Preempting {
        #[serde(default)]
        at: u64,
    },
    /// runner → hub: the machine is idle since SINCE (a cloud machine's watchdog said it; the hub's idle stop reads it,
    /// the runner backends design 3.4).
    Idle {
        #[serde(default)]
        since: u64,
    },

    // ---- the disk (editing-model design §4.8; `docs/develop/sleipnir.md`, "The disk guard")
    /// runner → hub: its disk and the register's items changed or gone since its last report (at hello, every 10 min,
    /// after a guard pass).
    Disk(Box<forseti::disk::DiskReport>),
    /// hub → runner: what to keep (in use, and pinned), on hello and at every change; the runner keeps the last ones
    /// it had while the hub is away.
    Pins {
        #[serde(default)]
        pins: forseti::disk::Pins,
    },
    /// hub → runner: the policy to keep, resolved for this runner's disk from the hub's settings, with its HASH (the
    /// runner keeps it by the hash and runs alone with the last one). Sent when the runner's report names another hash.
    DiskPolicy {
        hash: String,
        policy: Box<forseti::disk::policy::DiskPolicy>,
    },
    /// hub → runner: the user's `runner reclaim`: the runner plans it from its own register and policy (DRY_RUN: only
    /// answers the plan). It answers `reclaimed`, and, when not a dry run, `evicted` for ORDER after the pass.
    Reclaim {
        order: u64,
        #[serde(default)]
        dry_run: bool,
    },
    /// runner → hub: the plan of the `reclaim` of ORDER, in the order its items go.
    Reclaimed {
        order: u64,
        #[serde(default)]
        plan: Vec<forseti::disk::plan::Evict>,
    },
    /// hub → runner: remove these items of the register (order ORDER, for WHY); each is re-checked first.
    Evict {
        #[serde(default)]
        order: u64,
        #[serde(default)]
        ids: Vec<String>,
        #[serde(default)]
        why: String,
    },
    /// runner → hub: what a guard pass removed or kept, each with its reason (ORDER: the hub's order it answers; none:
    /// the runner's own pass).
    Evicted {
        #[serde(default)]
        order: Option<u64>,
        #[serde(default)]
        done: Vec<forseti::disk::Evicted>,
    },

    // ---- artifact presence (the runner owns what it holds; the hub keeps this as live state)
    /// runner → hub, right after `hello-ok`: every artifact it holds, so a hub whose store was reset learns presence
    /// without rebuilding anything.
    Inventory {
        #[serde(default)]
        artifacts: Vec<Held>,
    },
    /// runner → hub: it committed PROJECT's artifact KEY of VARIANT and KIND, whose content digest is DIGEST, BYTES in
    /// size, and whose build cost COST_S (`max(cpu_s, wall_s)`; 0 for a copy): the runner's own word, sent before the
    /// build's `finished`.
    Committed {
        project: String,
        key: String,
        variant: forseti::artifact::Variant,
        kind: String,
        digest: String,
        #[serde(default)]
        bytes: u64,
        #[serde(default)]
        cost_s: f64,
    },
    /// runner → hub, before a guard pass removes them: the artifact items (register ids) it is about to remove, each
    /// with why (artifact placement spec §7.2). The removal follows unless a pin came meanwhile.
    Evicting {
        #[serde(default)]
        items: Vec<(String, forseti::disk::plan::Why)>,
    },

    // ---- copies (artifact placement spec §6: source runner → hub → target runner, over the links)
    /// hub → runner (the copy's source): open PROJECT's artifact KEY of VARIANT and KIND for copy COPY (the copy job's
    /// id), and send it from OFFSET in `export-chunk` frames. It is pinned `active` there until the copy ends.
    Export {
        copy: String,
        project: String,
        key: String,
        variant: forseti::artifact::Variant,
        kind: String,
        #[serde(default)]
        offset: u64,
    },
    /// runner → hub: the export's chunk at OFFSET of TOTAL bytes (its bytes follow), the content digest of what is
    /// sent; with ERROR, no bytes: the export can't go on (the artifact is gone, no room for the archive).
    ExportChunk {
        copy: String,
        #[serde(default)]
        offset: u64,
        #[serde(default)]
        total: u64,
        #[serde(default)]
        digest: String,
        #[serde(default)]
        error: Option<String>,
        #[serde(skip)]
        bytes: Vec<u8>,
    },
    /// hub → runner (the copy's target): copy COPY of PROJECT's artifact KEY of VARIANT and KIND comes, TOTAL bytes
    /// whose content digest is DIGEST. The runner answers `import-part`.
    ImportBegin {
        copy: String,
        project: String,
        key: String,
        variant: forseti::artifact::Variant,
        kind: String,
        total: u64,
        digest: String,
    },
    /// runner → hub: what the target holds of copy COPY: a part of HAVE bytes (0: none), from where the copy goes on.
    ImportPart {
        copy: String,
        #[serde(default)]
        have: u64,
    },
    /// hub → runner: the copy's chunk at OFFSET of the source's stream of TOTAL bytes (its bytes follow). The stream
    /// (a tar of a folder, an image's archive) is not the artifact's size on the disk: the target ends the import at
    /// TOTAL.
    ImportChunk {
        copy: String,
        offset: u64,
        #[serde(default)]
        total: u64,
        #[serde(skip)]
        bytes: Vec<u8>,
    },
    /// runner → hub: the import of copy COPY ended: committed with DIGEST (the target's own reading), or ERROR.
    Imported {
        copy: String,
        #[serde(default)]
        digest: Option<String>,
        #[serde(default)]
        error: Option<String>,
    },
    /// hub → runner: copy COPY stops (an export closes; an import keeps its part for a resume).
    CopyCancel { copy: String },
    /// runner → hub: copy COPY ended because another copy of the same artifact is being made on this runner now (an
    /// import folder or an export staging file that another process holds): the copy is not failed and its source is not
    /// gone; the hub's copy waits (`busy`) for the runner's `item-free` of ITEM (runner disk owners design, 3.4 and 3.5).
    CopyBusy {
        copy: String,
        /// The register item that the live maker holds (`import:<..>` or `export:<..>`).
        item: String,
    },
    /// runner → hub: ITEM, which a live maker of this runner held (a `copy-busy` named it), is free: made, ended or
    /// released. The one event that asks a busy copy again. Sent by the runner when its own maker ends.
    ItemFree { item: String },

    // ---- resource telemetry (Task 38; `docs/develop/sleipnir.md`, "Resource telemetry")
    /// hub → runner: a viewer wants LEVEL's samples (IDS, none: all) every EVERY_MS at most; the runner clamps it to
    /// its `live_min_ms` and streams `telemetry` frames under ID until `telemetry-unwatch` or the link ends.
    TelemetryWatch {
        id: u64,
        level: super::telemetry::Level,
        #[serde(default)]
        ids: Vec<String>,
        #[serde(default)]
        every_ms: u64,
    },
    /// hub → runner: the viewer under ID is gone.
    TelemetryUnwatch { id: u64 },
    /// runner → hub: samples for watch ID, batched per 16 ms, at EVERY_MS (the rate the runner settled on), and the
    /// markers since the last batch.
    Telemetry {
        id: u64,
        #[serde(default)]
        every_ms: u64,
        #[serde(default)]
        samples: Vec<super::telemetry::Sample>,
        #[serde(default)]
        markers: Vec<super::telemetry::Marker>,
    },
    /// hub → runner: the stored history a viewer asks for.
    TelemetryRange {
        id: u64,
        range: super::telemetry::Range,
    },
    /// runner → hub: the history asked for under ID.
    TelemetryRanged {
        id: u64,
        #[serde(default)]
        ranged: super::telemetry::Ranged,
    },

    // ---- keep-alive and end
    /// AT is the sender's clock in seconds; MS the same in milliseconds (0: not sent), which the answer echoes.
    Ping {
        #[serde(default)]
        at: u64,
        #[serde(default)]
        ms: u64,
    },
    /// The answer to a `ping`: its AT and MS echoed, and NOW_MS the answerer's clock (ms) as it answered. The hub reads
    /// the runner's clock from it NTP-style: the runner's NOW_MS against the midpoint of its own send (MS) and receipt.
    /// SLOW: a runner's oldest blocking call in flight (serve frame loop design, item 5); none: no call runs.
    /// WATCH: why the runner has no file watches (it looks at its attempts' folders every `TICK` instead of on the
    /// OS's word); none: it has them. Never silent: `runner list` shows it.
    Pong {
        #[serde(default)]
        at: u64,
        #[serde(default)]
        ms: u64,
        #[serde(default)]
        now_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slow: Option<SlowCall>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        watch: Option<String>,
    },
    /// A clean end; an EOF without it is `link-lost`.
    Bye {
        #[serde(default)]
        why: String,
        /// This `serve` did not start, since another runner has the account: that one's folder, hub and process. The hub
        /// dials it again only when the user asks. None: any other end.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
    },

    /// A frame a newer peer sends that this side doesn't know.
    #[serde(other)]
    Unknown,
}

impl Frame {
    /// A clean end, for WHY.
    pub fn bye(why: impl Into<String>) -> Frame {
        Frame::Bye {
            why: why.into(),
            account: None,
        }
    }

    /// The `units` answer of a listing: TEXT, or ERR when the command could not run.
    pub fn units_listed(r: JobRef, text: String, err: Option<String>) -> Frame {
        Frame::Units {
            r,
            text,
            err,
            phase: UnitsPhase::Listed,
            programs: vec![],
            no_key: vec![],
        }
    }

    /// The second `units` answer of an output-keyed stage, after the build: the PROGRAMS with their digests, the units
    /// that have a typed reason for no key (NO_KEY), or ERR when the programs could not be listed at all.
    pub fn units_built(
        r: JobRef,
        programs: Vec<ProgramDigest>,
        no_key: Vec<(String, forseti::unitkey::Unkeyed)>,
        err: Option<String>,
    ) -> Frame {
        Frame::Units {
            r,
            text: String::new(),
            err,
            phase: UnitsPhase::Built,
            programs,
            no_key,
        }
    }

    /// The frame as a log line may show it, without its bytes; `None` for a `key` frame, which is never logged.
    pub fn loggable(&self) -> Option<String> {
        match self {
            Frame::Key(_) => None,
            f => serde_json::to_string(f).ok(),
        }
    }

    /// The attempt a job frame is about.
    pub fn job(&self) -> Option<&JobRef> {
        match self {
            Frame::Job { r, .. }
            | Frame::Admit { r, .. }
            | Frame::Refuse { r, .. }
            | Frame::SyncHave { r, .. }
            | Frame::SyncNeed { r, .. }
            | Frame::Blob { r, .. }
            | Frame::Bundle { r, .. }
            | Frame::OriginFetch { r, .. }
            | Frame::Start { r, .. }
            | Frame::UnitsAsk { r, .. }
            | Frame::Units { r, .. }
            | Frame::UnitsPlan { r, .. }
            | Frame::Started { r, .. }
            | Frame::Log { r, .. }
            | Frame::StreamOpen { r }
            | Frame::StreamData { r, .. }
            | Frame::StreamCredit { r, .. }
            | Frame::StreamClose { r, .. }
            | Frame::Returned { r, .. }
            | Frame::Row { r, .. }
            | Frame::Tests { r, .. }
            | Frame::Active { r, .. }
            | Frame::Key(Key { r, .. })
            | Frame::KeyUse { r, .. }
            | Frame::Finished { r, .. }
            | Frame::Cancel { r }
            | Frame::Froze { r, .. }
            | Frame::Thawed { r, .. }
            | Frame::Freeze { r, .. }
            | Frame::Thaw { r }
            | Frame::Priority { r, .. }
            | Frame::Attach { r, .. }
            | Frame::Done { r } => Some(r),
            _ => None,
        }
    }

    /// The bytes that follow the frame on the wire (`log`, `returned`, `blob`, `bundle`, `export-chunk`,
    /// `import-chunk`).
    pub fn payload(&self) -> Option<&[u8]> {
        match self {
            Frame::Log { bytes, .. }
            | Frame::StreamData { bytes, .. }
            | Frame::Returned { bytes, .. }
            | Frame::Blob { bytes, .. }
            | Frame::Bundle { bytes, .. }
            | Frame::ExportChunk { bytes, .. }
            | Frame::ImportChunk { bytes, .. } => Some(bytes),
            _ => None,
        }
    }

    pub(super) fn payload_mut(&mut self) -> Option<&mut Vec<u8>> {
        match self {
            Frame::Log { bytes, .. }
            | Frame::StreamData { bytes, .. }
            | Frame::Returned { bytes, .. }
            | Frame::Blob { bytes, .. }
            | Frame::Bundle { bytes, .. }
            | Frame::ExportChunk { bytes, .. }
            | Frame::ImportChunk { bytes, .. } => Some(bytes),
            _ => None,
        }
    }
}
