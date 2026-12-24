//! The runners' methods (runners plan, Task 19; `docs/guide/runners.md`, `docs/develop/hub.md`, "Runners: the
//! registry"): the machines that run the hub's jobs, kept in the hub's registry.  Every method is the user's but
//! `runners/disk`, which an agent may read: an agent can't add, bench or remove a machine, reclaim its disk or pin an
//! item there.  A change of the list is a `bus/change` of the store `runners` (docs/develop/bus.md); `runners/list` is the read.

use super::{Empty, invalid, method};
use crate::registry::Method;
use crate::types::{AbsPath, Bounded, Cursor, Id, KeyName, RunnerKeys, null_as_empty};
use crate::wire::Error;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// What a runner may see of the user's work.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Trust {
    /// The user's own machine: every job, every key.
    Mine,
    /// A machine drgnx starts in the user's cloud account: private code and only its listed keys.
    MyCloud,
    /// Somebody else's: public code only.
    Shared,
}

/// What the machine is for: a `dedicated` machine only runs jobs; a `shared` one also has a person at it, whose session
/// the jobs give way to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    Dedicated,
    Shared,
}

/// Whether a person works at a machine now: a session of a person's (a seat or a terminal) that is active, not locked
/// and not idle. The runner says it in its `ready`; the hub never decides it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Presence {
    Present,
    Away,
}

/// Which jobs a runner takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Accept {
    All,
    Heavy,
}

/// `runners/add`'s params.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddParams {
    /// The host as the user's ssh knows it (`ssh <host>`).
    pub host: Bounded<String, 255>,
    pub trust: Trust,
    /// The runner's name (default: the host's first label).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<Id>,
    /// Default `shared` for an SSH machine (a person may work at it); `dedicated` for a machine drgnx starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<Role>,
    /// Default `all`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accept: Option<Accept>,
    /// The one folder drgnx keeps on the runner (default `~/.drgnx-runner`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<AbsPath>,
    /// What the runner's units and containers are named after (default `drgnx-`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<Bounded<String, 32>>,
    /// A Mac: run as an account other than `drgnx-runner` (`--allow-own-account`). Its home, keychain and privacy (TCC)
    /// grants are reachable by file permissions; the sandbox still applies to every job.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_own_account: bool,
    /// A Mac: run as an administrator (`--allow-admin`; Linux takes one without it). The account can gain root through
    /// sudo with its password, and on a Mac through admin authorisation prompts; the sandbox still applies to every job.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_admin: bool,
    /// What a shared machine keeps for its user while the user is present, MiB (`--reserve-mib`, at least 1024, or 0;
    /// default 4096). The hub writes it into the machine's `jobs.sizing` key `reserve-mib`, the one place the value lives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserve_mib: Option<u64>,
    /// What a shared machine keeps for its user, threads (`--reserve-threads`; default 4). Written into the machine's
    /// `jobs.sizing` key `reserve-threads`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserve_threads: Option<u32>,
    /// What a shared machine keeps for its user's working set while the user is away, MiB (`--away-reserve-mib`).
    /// Written into the key `away-reserve-mib`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub away_reserve_mib: Option<u64>,
    /// What a dedicated machine keeps for its operating system beyond its floor, MiB (`--dedicated-reserve-mib`).
    /// Written into the key `dedicated-reserve-mib`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedicated_reserve_mib: Option<u64>,
    /// What a dedicated machine keeps free of jobs, threads (`--dedicated-reserve-threads`). Written into the key
    /// `dedicated-reserve-threads`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedicated_reserve_threads: Option<u32>,
    /// The IO gate's limit, percent (`--io-pct`, 1 to 100): no job starts while the runner's IO `full avg10` is above it
    /// (default the role's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub io_pct: Option<u64>,
    /// The host key fingerprints the user confirmed (`--pin SHA256:...`, from `runners/probe-host`'s `host_keys`): the
    /// hub records the presented keys that match, and refuses when the host presents none of them. Needed only for a
    /// host that the user's own `known_hosts` does not know; the hub never prompts for it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pin: Vec<Bounded<String, 64>>,
}

/// `runners/probe-host`'s params.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProbeParams {
    pub host: Bounded<String, 255>,
    /// The host key fingerprints the user confirmed, as in [`AddParams::pin`]: the probe then goes on past the host key
    /// to the host's facts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pin: Vec<Bounded<String, 64>>,
}

/// A runner by name (`runners/check`, `bench`, `unbench`).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ByName {
    pub name: Id,
}

/// `runners/set`'s params: what changes.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetParams {
    pub name: Id,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust: Option<Trust>,
    /// A new role goes to the linked runner in a `machine` frame: it applies at once, with no restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<Role>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accept: Option<Accept>,
    /// The reserve of a shared machine for its user, MiB (at least 1024, or 0): written into the machine's `jobs.sizing`
    /// key `reserve-mib`. A reserve change goes to the linked runner in a `machine` frame, so it applies at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserve_mib: Option<u64>,
    /// The reserve of a shared machine for its user, threads: written into the key `reserve-threads`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserve_threads: Option<u32>,
    /// What a shared machine keeps while its user is away, MiB: written into the key `away-reserve-mib`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub away_reserve_mib: Option<u64>,
    /// What a dedicated machine keeps for its operating system, MiB: written into the key `dedicated-reserve-mib`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedicated_reserve_mib: Option<u64>,
    /// What a dedicated machine keeps free of jobs, threads: written into the key `dedicated-reserve-threads`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedicated_reserve_threads: Option<u32>,
    /// The timing island (`--island`): a CPU list of whole L3 groups (`0-5,12-17`) timing jobs run on; empty removes
    /// it. A change reconnects the runner, whose `serve` checks it against the machine's caches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub island: Option<Bounded<String, 64>>,
    /// The IO gate's limit, percent (`--io-pct`, 1 to 100); a change reconnects the runner, so it applies at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub io_pct: Option<u64>,
    /// Jobs may start there on battery (`--battery-ok on|off`; true is the default); false pauses them until mains power.
    /// It goes to the linked runner in a `rules` frame, so it applies at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub battery_ok: Option<bool>,
}

/// `runners/feature`'s params: an opt-in container feature (`sandbox`, `udmabuf`, `render`, `kvm`) switched on or off
/// for the jobs of one project on one runner. Only the user does this; a runner offers it to a job only while it is a
/// `mine` runner.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FeatureParams {
    pub name: Id,
    /// The project whose jobs get the feature (the job's project key).
    pub project: Bounded<String, 128>,
    pub feature: Bounded<String, 32>,
    pub on: bool,
}

/// `runners/remove`'s params: `confirm` must be true.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoveParams {
    pub name: Id,
    pub confirm: bool,
}

/// What reaches a host over ssh under the generated config (`ssh -G`): shown before the user adds it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Effective {
    pub forward_agent: bool,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub forwards: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<String>,
}

/// What a host is, once it meets the runner contract.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HostFacts {
    pub arch: String,
    pub os: String,
    pub cores: u32,
    pub mem_mib: u64,
    pub disk_free_gb: u64,
    pub podman: String,
    pub linger: bool,
    pub landlock_abi: u32,
    pub battery: bool,
}

/// One thing a host lacks, and what the user runs there to fix it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Missing {
    pub what: String,
    pub fix: String,
}

/// `runners/probe-host`'s answer: what applies to the connection, and the host's facts or what it lacks.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Probed {
    pub effective: Effective,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub facts: Option<HostFacts>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub missing: Vec<Missing>,
    /// Where the host's key stands (none for a runner that does not use the user's ssh).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_key: Option<HostKeyState>,
    /// The keys an unknown host presented, to check and confirm with `--pin` (the host's facts are not read before).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub host_keys: Vec<HostKeyFp>,
}

/// Where a host's key stands at `runners/probe-host`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum HostKeyState {
    /// The user's own `known_hosts` holds the host's key: nothing to confirm.
    Known,
    /// The host is unknown: its keys are in `host_keys`, and `add` needs `pin`.
    Unconfirmed,
    /// The confirmed fingerprints match what the host presents: `add` records those keys.
    Pinned,
}

/// A host key as the user checks it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HostKeyFp {
    /// The key's algorithm, for example `ssh-ed25519`.
    pub algo: String,
    /// `SHA256:` and the key's hash, as `ssh-keygen -l` prints it.
    pub sha256: String,
}

/// Where a runner stands in the queue: one state, its data and the times it needs. The words a person reads are
/// [`RunnerStatus::text`], made at the edge (the runner list, the map): nobody parses them.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub enum RunnerStatus {
    /// The hub has no link to it (not linked yet).
    NotConnected,
    /// In rotation: it gets jobs.
    Ready,
    /// Its bundle passed no health check yet; FAILED is why the last one failed, when one ran.
    Unproven {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failed: Option<String>,
    },
    /// It speaks protocol THEIRS; the hub speaks OURS.
    OldProtocol {
        theirs: u32,
        ours: u32,
    },
    /// Out of rotation after two strikes: REASON of the strike that benched it, and the wall seconds of its last two
    /// strikes.
    Benched {
        reason: String,
        strikes_at: Vec<u64>,
    },
    /// It needs a login: COMMAND is what the user runs there.
    NeedsLogin {
        command: String,
    },
    NeedsKeys,
    /// Waits for the user's confirm.
    AwaitingConfirm,
    /// Its health checks got no answer three times in a row since SINCE (wall seconds): WHY, in the words of the last
    /// one. Its health is not known; it is no failure and no bench, and the next check that answers ends it.
    Unanswered {
        since: u64,
        why: String,
    },
    Unreachable,
    Sleeping,
    /// Its jobs end, and it gets no new one.
    Draining,
    /// Its jobs end, then its bundle is upgraded.
    DrainingForUpgrade,
    Preempting,
    /// A bundle copy runs: DETAIL says how far.
    Copying {
        detail: String,
    },
}

impl RunnerStatus {
    /// The runner list's words: `ready`, `benched: REASON (HH:MM, HH:MM)` (UTC), `needs a login: CMD`, ...
    pub fn text(&self) -> String {
        match self {
            RunnerStatus::NotConnected => "not connected".into(),
            RunnerStatus::Ready => "ready".into(),
            RunnerStatus::Unproven { failed: None } => "unproven: its health check runs".into(),
            RunnerStatus::Unproven { failed: Some(why) } => {
                format!("unproven: its health check failed: {why}")
            }
            RunnerStatus::OldProtocol { theirs, ours } => {
                format!("old protocol {theirs} (hub {ours}): ratatoskr runner upgrade NAME")
            }
            RunnerStatus::Benched { reason, strikes_at } => {
                let times: Vec<String> = strikes_at
                    .iter()
                    .map(|t| format!("{:02}:{:02}", (t / 3600) % 24, (t / 60) % 60))
                    .collect();
                if times.is_empty() {
                    format!("benched: {reason}")
                } else {
                    format!("benched: {reason} ({})", times.join(", "))
                }
            }
            RunnerStatus::NeedsLogin { command } => format!("needs a login: {command}"),
            RunnerStatus::NeedsKeys => "needs keys".into(),
            RunnerStatus::AwaitingConfirm => "waits for your confirm".into(),
            RunnerStatus::Unanswered { why, .. } => {
                format!("health not known: its checks got no answer: {why}")
            }
            RunnerStatus::Unreachable => "unreachable".into(),
            RunnerStatus::Sleeping => "sleeping".into(),
            RunnerStatus::Draining => "draining".into(),
            RunnerStatus::DrainingForUpgrade => {
                "draining: its bundle is upgraded once its jobs end".into()
            }
            RunnerStatus::Preempting => "preempting".into(),
            RunnerStatus::Copying { detail } => detail.clone(),
        }
    }

    /// Whether it is in rotation.
    pub fn is_ready(&self) -> bool {
        matches!(self, RunnerStatus::Ready)
    }
}

/// A runner as the registry lists it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Runner {
    pub name: String,
    pub host: String,
    pub trust: Trust,
    pub role: Role,
    pub accept: Accept,
    pub root: String,
    pub prefix: String,
    pub arch: String,
    pub os: String,
    pub cores: u32,
    pub mem_mib: u64,
    pub disk_free_gb: u64,
    pub podman: String,
    pub linger: bool,
    pub landlock_abi: u32,
    /// What the host has that a job may ask for (a GPU, ...).
    #[serde(default, deserialize_with = "null_as_empty")]
    pub features: Vec<String>,
    /// Its bench: how many times the reference workload's speed (absent: not benched).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<f64>,
    /// Where the runner stands: the state with its data (a bench's reason and times, the login command to run). Words for
    /// a person are [`RunnerStatus::text`].
    pub state: RunnerStatus,
    pub strikes: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_strike: Option<String>,
    /// Jobs running there now.
    pub jobs: u32,
    /// When it was last checked (seconds since the epoch).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<f64>,
    /// The reserve for the user, MiB, when the machine's `jobs.sizing` key `reserve-mib` sets one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserve_mib: Option<u64>,
    /// The reserve for the user, threads, when the machine's `jobs.sizing` key `reserve-threads` sets one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserve_threads: Option<u32>,
    /// What a shared machine keeps while its user is away, MiB, when the key `away-reserve-mib` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub away_reserve_mib: Option<u64>,
    /// What a dedicated machine keeps for its operating system, MiB, when the key `dedicated-reserve-mib` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedicated_reserve_mib: Option<u64>,
    /// What a dedicated machine keeps free of jobs, threads, when the key `dedicated-reserve-threads` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedicated_reserve_threads: Option<u32>,
    /// Why the runner gets no job: its floor and reserve leave no room in the memory it has, with the numbers and the
    /// ways out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_room: Option<String>,
    /// Why the runner still runs an older bundle than the hub's (the copy at its last link failed, and why); absent:
    /// it runs the hub's own. `runners/upgrade` tries again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_bundle: Option<String>,
    /// Who paused the runner (`runners/pause`): it gets no new job, its running jobs end as they would, and its health
    /// checks wait until `runners/resume`. Absent: not paused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_by: Option<String>,
    /// How its link is now: always written, `null` until the hub heard the runner and read its clock.
    #[serde(default)]
    pub link: Option<LinkHealth>,
    /// What its ladder read at its last report: how much memory our jobs use there and how much the rest of the machine
    /// uses, and the jobs it froze for other programs' load. Absent until the runner has reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load: Option<MemLoad>,
    /// Whether a person works at the machine, from its last `ready`. Absent until the runner has reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence: Option<Presence>,
}

/// A runner's memory load as its ladder reads it (MiB), and the jobs it froze because other programs use the memory.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct MemLoad {
    /// What our jobs use (their used memory, never their page cache).
    pub ours_mib: u64,
    /// What the rest of the machine uses.
    pub others_mib: u64,
    /// The jobs the ladder froze for that load.
    #[serde(default)]
    pub frozen: Vec<String>,
}

/// A call of a runner's `serve` that has run a long time: what it is (`contract`, `launch`, `disk-report`...), the
/// attempt it is for (`<job>.<attempt>`; absent: the runner's own), and how long it had run at the runner's last `pong`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SlowCall {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<String>,
    pub age_ms: u64,
}

/// A runner's link as the hub last saw it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LinkHealth {
    /// The round trip of its last `ping`, in milliseconds.
    pub ping_ms: u64,
    /// Its clock minus the hub's, in milliseconds, as its last `pong` read it.
    pub skew_ms: i64,
    /// How sure `skew_ms` is: it is right within this many milliseconds.
    pub skew_within_ms: u64,
    /// When any frame of it last came (seconds since the epoch, the hub's clock).
    pub heard_at: u64,
    /// When the machine was read for its last `ready` (milliseconds since the epoch, the hub's clock, by `skew_ms`);
    /// absent when it did not say. `runner list` shows its age when it is older than one `ready` period (2 s).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_at_ms: Option<u64>,
    /// The runner's oldest call in flight at its last `pong`, when it had run past the hub's bound (60 s): the runner
    /// answers, but that call is stuck. Not a strike and not a lost link. Absent: none runs that long.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slow: Option<SlowCall>,
    /// Why the runner's `serve` has no file watches (the OS refused them): it then looks at its attempts' folders every
    /// 100 ms instead of on the OS's word, which costs CPU. Absent: it has the watches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch: Option<String>,
}

/// `runners/list`'s answer.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Runners {
    #[serde(default, deserialize_with = "null_as_empty")]
    pub runners: Vec<Runner>,
    /// The `runners` store's place on the change bus, read before the rows: a client that follows the store from
    /// here misses nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<straumr::Cursor>,
}

/// `runners/remove`'s answer.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Removed {
    pub name: String,
}

/// `runners/keys`' params: the job keys the editor read from the user's store. No `Debug`: it holds keys.
#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KeysParams {
    pub keys: RunnerKeys,
}

/// The names of the job keys the hub holds or needs, never a value: `runners/keys-held`'s answer, and the data of the
/// event `runners/need-keys`.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct KeyNames {
    #[serde(default, deserialize_with = "null_as_empty")]
    pub names: Vec<KeyName>,
}

/// What a runner's health check found.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum HealthVerdict {
    /// Every part passed: the runner is proven.
    Pass,
    /// A part gave no answer: no pass and no failure.
    Unknown,
    /// A part answered and failed.
    Fail,
}

/// The data of the event `runners/health-ended`: runner NAME's health check ended with VERDICT, and REASON says in words
/// what did not pass (empty on a pass). A command that waits for a runner's canary (`ratatoskr update`) waits on it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HealthEnded {
    pub name: String,
    pub verdict: HealthVerdict,
    #[serde(default)]
    pub reason: String,
}

/// `runners/audit`'s params: the rows of one job, one key, or every row.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AuditParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<Id>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<KeyName>,
    /// How many rows at most: 1 to [`AUDIT_MAX_LIMIT`]; [`AUDIT_DEFAULT_LIMIT`] when not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `next` of the page before; the same `job` and `key` must come with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
}

/// How many rows `runners/audit` answers when `limit` is not given.
pub const AUDIT_DEFAULT_LIMIT: u32 = 200;
/// The most rows `limit` of `runners/audit` may ask for.
pub const AUDIT_MAX_LIMIT: u32 = 1000;

/// What an audit row records.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum AuditKind {
    /// The hub sent the key to the attempt (what the hub knows for sure).
    Sent,
    /// The job read the key, as its runner reports it.
    Use,
}

/// One `key_sent` or `key_use` record: the key's name, never its value.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AuditRow {
    pub kind: AuditKind,
    pub job: String,
    pub attempt: u32,
    pub key: KeyName,
    pub runner: String,
    /// Seconds since the epoch.
    pub at: u64,
    /// The runner said so; the hub can't check it (every `use` row).
    #[serde(default)]
    pub runner_reported: bool,
}

/// `runners/audit`'s answer, oldest first.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Audit {
    #[serde(default, deserialize_with = "null_as_empty")]
    #[schemars(length(max = 1000))]
    pub rows: Vec<AuditRow>,
    /// The `cursor` of the next page; missing at the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
    /// How many rows follow this page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<u64>,
}

/// `runners/disk`'s params: one machine's disk, or every machine's.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiskParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<Id>,
}

/// One kind's use of a machine's disk.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiskClass {
    /// `job-folder`, `output`, `artifact`, `build-dir`, `slot`, `cache`, `image`, … (`forseti::disk::ItemKind`).
    pub kind: String,
    pub items: u32,
    pub bytes: u64,
    /// What may go now (past its age, not pinned or in use).
    pub evictable_bytes: u64,
    /// The kind's soft budget there (its share of `budget`; none: the hub has no policy for the machine).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<u64>,
}

/// One item on a machine's disk.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiskEntry {
    pub id: String,
    pub kind: String,
    pub owner: String,
    pub bytes: u64,
    /// Seconds since the epoch.
    pub last_used: u64,
    /// `active`, `idle`, `evictable` or `pinned`; `refused: REASON` for an item the runner refused to remove.
    pub state: String,
    /// What the runner says of the state (`in budget`, `held by a job`, `planned: past max-age`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// CPU-seconds saved per gigabyte it holds (none: the runner has not said).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    /// The value rests on the kind's prior cost: nothing was measured.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prior: bool,
    /// What it costs to make the item again, seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_s: Option<f64>,
    /// Its decayed use count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uses: Option<f64>,
    /// The style of its kind there: `value`, `lru` or `never`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
}

/// One machine's disk, as its runner last reported it (bytes; GB is 10⁹).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct MachineDisk {
    pub name: String,
    pub free: u64,
    pub total: u64,
    /// What drgnx keeps there.
    pub ours: u64,
    /// The owner's cap there, when one is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota: Option<u64>,
    /// btrfs's unallocated bytes, on a btrfs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub btrfs_unallocated: Option<u64>,
    /// The budget (the quota, a kind's `max`, `total`) the runner's last disk pass could not meet: it removed no live item
    /// for it, and this names the biggest item that stays (held by a running job, a pin or its `min-age`) and the biggest
    /// pool folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_short: Option<QuotaShort>,
    /// Each filesystem the runner's folders live on, as its adapters read them (the runner folder's first).
    #[serde(default, deserialize_with = "null_as_empty")]
    pub fs: Vec<DiskFs>,
    /// The storage may vanish (an instance store, a hosted runner's work disk): nothing is pinned there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ephemeral: bool,
    /// The policy's stop floor `S`: below it running jobs stop (none: the hub has no policy for the machine).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_floor: Option<u64>,
    /// `F_low`: below it cleanup starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clean_below: Option<u64>,
    /// `F_high`: cleanup goes on until this much is free.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clean_to: Option<u64>,
    /// What drgnx may keep there, all kinds (`disk.total`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<u64>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub classes: Vec<DiskClass>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub items: Vec<DiskEntry>,
}

/// A budget that no removal can meet (bytes): OVER stay above it although everything that may go would go.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuotaShort {
    /// Which budget: `quota`, `total`, or `max/KIND` (a kind's hard `max`, `max/output`).
    pub budget: String,
    pub over: u64,
    /// The biggest item that stays (its disk register id), and its size.
    pub holder: String,
    pub holder_bytes: u64,
    /// What holds it.
    pub held_by: HeldBy,
    /// The biggest pool folder that stays (its disk register id), and its size: what the user may remove.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_bytes: Option<u64>,
}

/// What holds the biggest item that stays over an unmet quota.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum HeldBy {
    /// A running job uses it.
    Running,
    /// A queued job needs it.
    QueuedJob,
    /// It is the newest pool folder of its stage.
    NewestOfStage,
    /// The user pinned it.
    UserPin,
    /// It was used within its kind's `min-age`.
    Young,
    /// It is the blob store, which goes by its sweep only.
    BlobStore,
}

/// One filesystem of a machine (bytes). `level` is `ok`, `warn` or `alarm`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct DiskFs {
    pub mount: String,
    pub fstype: String,
    pub free: u64,
    pub total: u64,
    /// The smaller of the free space and a quota's.
    pub effective_free: u64,
    pub level: String,
    /// An adapter read this type; false: only the common readings.
    pub adapter: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub network: bool,
    /// A tmpfs: its use is memory.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub memory: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inodes_free: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inodes_total: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_free: Option<u64>,
    /// The device's mean time per IO since boot, ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temp_c: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub btrfs: Option<DiskBtrfs>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub notes: Vec<DiskNote>,
}

/// btrfs's allocation (bytes) and where its levels put it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiskBtrfs {
    pub unallocated: u64,
    pub data_total: u64,
    pub data_used: u64,
    pub meta_total: u64,
    pub meta_used: u64,
    /// Allocated less used, in data chunks.
    pub slack: u64,
    /// `ok`, `warn` (under 32 GiB unallocated), `floor` (under 16) or `hold` (under 4).
    pub level: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reclaim_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reclaim_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic_reclaim: Option<bool>,
    /// How long the reclaim counters have stood still, seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub still_s: Option<u64>,
}

/// What an adapter found on a filesystem; `command` is for the user to run, never the runner.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiskNote {
    pub level: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

/// `runners/disk`'s answer.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Disks {
    #[serde(default, deserialize_with = "null_as_empty")]
    pub machines: Vec<MachineDisk>,
}

/// `runners/net`'s params: one runner's network facts, or every runner's.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NetParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<Id>,
}

/// One address of a runner's interface: `10.0.0.5/24` and its class (`public`, `lan`, `ula`, `link_local`, `cgnat`,
/// `loopback`, `host_own`, `never`; the classes of the web policy).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NetAddress {
    pub addr: String,
    pub class: String,
}

/// One interface of a runner's host (runner networking design §4.3).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct NetInterface {
    pub iface: String,
    /// `ethernet`, `wireguard`, `tun`, `bridge` or `other`.
    pub kind: String,
    pub up: bool,
    /// The MTU in bytes (0: not read).
    pub mtu: u32,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub addrs: Vec<NetAddress>,
    /// The overlay tool the interface's name suggests (a guess: it changes only this text).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// One runner's interfaces and what they say.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct RunnerNet {
    pub name: String,
    /// Whether the runner's probe has answered: until it has, no interface is known.
    pub probed: bool,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub interfaces: Vec<NetInterface>,
    /// What the facts say that the user may want to act on (a tunnel's MTU, an interface that is down).
    #[serde(default, deserialize_with = "null_as_empty")]
    pub notes: Vec<String>,
}

/// `runners/net`'s answer.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Nets {
    #[serde(default, deserialize_with = "null_as_empty")]
    pub runners: Vec<RunnerNet>,
}

/// `runners/reclaim`'s params.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReclaimParams {
    pub name: Id,
    /// List what would go; remove nothing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dry_run: bool,
    /// A dry run's page: the plan's items from this place on (the answer holds at most 256). A real order is sent once,
    /// so an offset with no `dry_run` is refused.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub offset: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// `runners/reclaim`'s answer: the items ordered removed (or, dry, that would be), in order, from the params' `offset`
/// on, and TOTAL, how many the whole plan holds (more than `ids` when the list is cut to its cap: page with `offset`).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Reclaimed {
    #[serde(default, deserialize_with = "null_as_empty")]
    pub ids: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dry_run: bool,
    #[serde(default)]
    pub total: u64,
}

/// `runners/disk/why`'s params: item ID on runner NAME.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiskWhyParams {
    pub name: Id,
    pub id: Bounded<String, 512>,
}

/// `runners/disk/why`'s answer: the lines that say why the item is in its state (its state with the reason, the step and
/// rule that planned it, a refusal, the settings that matter).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct DiskWhy {
    #[serde(default, deserialize_with = "null_as_empty")]
    pub lines: Vec<String>,
}

/// `runners/pin`'s params: item ID on runner NAME kept (ON) or let go.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PinParams {
    pub name: Id,
    pub id: Bounded<String, 512>,
    pub on: bool,
}

/// How a check, a stage or a job ended, in four words: the other lines (merge gates, urdr's records) read nothing finer.
/// `fail` is the code's: a red. `infra` is the machine's: no result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    Pass,
    Fail,
    Infra,
    Stopped,
}

/// Whose check it is: an author's (an agent's or the user's tip, the default) or a merge gate's (`jobs check --role
/// gate`: the user's or the manager's only; its pack is the base commit's and it shares no warm state with authors).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum CheckRole {
    #[default]
    Author,
    Gate,
}

/// How soon a check's jobs go (`jobs check --priority`, `STAGE@PRIORITY`, a stage's `priority` in the pack): the
/// scheduler's P1, P2, P3 and P5. `urgent` is the user's and the manager's only; a builder's check goes up to `gate`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum CheckPriority {
    Urgent,
    Gate,
    Author,
    Background,
}

impl CheckPriority {
    /// The scheduler's priority number (1 is the highest).
    pub fn number(self) -> u8 {
        match self {
            CheckPriority::Urgent => 1,
            CheckPriority::Gate => 2,
            CheckPriority::Author => 3,
            CheckPriority::Background => 5,
        }
    }

    /// The word of this priority (`urgent`, `gate`, `author` or `background`).
    pub fn name(self) -> &'static str {
        match self {
            CheckPriority::Urgent => "urgent",
            CheckPriority::Gate => "gate",
            CheckPriority::Author => "author",
            CheckPriority::Background => "background",
        }
    }

    /// The priority that WORD names.
    pub fn parse(word: &str) -> Option<CheckPriority> {
        [
            CheckPriority::Urgent,
            CheckPriority::Gate,
            CheckPriority::Author,
            CheckPriority::Background,
        ]
        .into_iter()
        .find(|p| p.name() == word)
    }

    /// The word of the scheduler's priority number N (1 to 5); `author` and `background` stand for 4 and 5 too.
    pub fn of_number(n: u8) -> CheckPriority {
        match n {
            0 | 1 => CheckPriority::Urgent,
            2 => CheckPriority::Gate,
            3 | 4 => CheckPriority::Author,
            _ => CheckPriority::Background,
        }
    }
}

/// How one test row ended (`pass`, `fail`, `skip`, or `crash`: its process died).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum TestVerdict {
    Pass,
    Fail,
    Skip,
    Crash,
}

/// One test of a stage, by name: what a process gate reads (a red row ran and failed).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TestRow {
    pub name: String,
    pub verdict: TestVerdict,
}

/// One stage's end, as `runners/check-ended` carries it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct StageEnded {
    pub job: String,
    pub stage: String,
    pub verdict: Verdict,
    /// `(ran, failed)` rows its parser counted; none: the stage has no rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tests: Option<(u32, u32)>,
    /// Where it ran (`local` or a runner's name); empty when it never started.
    pub machine: String,
    /// Seconds since the epoch.
    pub started: u64,
    pub ended: u64,
    /// Its log's path on the hub.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
    /// Each test it ran, by name and verdict (a gate's red and green are read from these).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rows: Vec<TestRow>,
    /// The command it ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// The selector of a filtered run (`STAGE=SELECTOR`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<String>,
    /// The hash of the names of the tests it listed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_set: Option<String>,
}

/// A finished check, once its rows are final in `runtime.db` (the event `runners/check-ended`; in process,
/// `Queue::on_check_ended`).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct CheckEnded {
    pub check: String,
    pub project: String,
    /// The frozen tree's key (the commit's tree, plus the overlay's input key when anything was uncommitted).
    pub tree: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    pub role: CheckRole,
    /// The worst of its stages: infra over fail over stopped over pass.
    pub verdict: Verdict,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub stages: Vec<StageEnded>,
    /// The artifact keys its stages used.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub artifacts: Vec<String>,
    /// Why the hub refused the check before it made a job (the check then has no stages and its verdict is fail);
    /// none for a check that ran. Boxed: a check that ran has none, and an inline reason would make every end large.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<Box<Refusal>>,
}

/// Why the hub refused a check before it made a job. The check's record keeps it ([`CheckEnded::refused`]), and the
/// `jobs/check` error (`invalid-params`) carries it in its `data` ([`CheckRefusedData`]).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Refusal {
    /// Stage `reader` reads `path`, which stage `writer` of the same check writes. A check freezes its tree once, and
    /// the writer's changes come back to the worktree at its end, never to that tree: the reader would read the file as
    /// it was before (a `needs` edge does not change that). Run the writer first, then the reader.
    ReadsAWrite {
        reader: String,
        writer: String,
        path: String,
    },
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::ReadsAWrite {
                reader,
                writer,
                path,
            } => write!(
                f,
                "stage `{reader}` reads `{path}`, which stage `{writer}` of this check writes: run `{writer}` first \
                 (its patch is applied to your tree), then `{reader}`"
            ),
        }
    }
}

/// The `data` of the `jobs/check` error for a refused check: the check's id (its record keeps the reason) and the reason.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckRefusedData {
    pub check: String,
    pub refused: Refusal,
}

/// `jobs/check`'s params: the worktree, the stage words (a stage, `STAGE=SELECTOR`, or a pipeline of the project file)
/// and what the run is.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckParams {
    pub worktree: AbsPath,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub stages: Vec<Bounded<String, 512>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<Bounded<String, 64>>,
    /// Every job runs again: nothing is joined or reused.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fresh: bool,
    /// `jobs check --image`: the toolchain image of every stage that runs in one, a reference by digest
    /// (`NAME@sha256:HEX`), instead of the project file's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<Bounded<String, 256>>,
    /// `gate`: the user's connections only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<CheckRole>,
    /// `--priority`: the priority of every stage that has no `STAGE@PRIORITY` word. None: a stage's own `priority` in the
    /// pack, else `gate` for a gate's check and `author` for an author's. `urgent` is the user's connections only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<CheckPriority>,
}

/// One stage of a started check: its job, and a note when the job is another's or was not needed.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StageStarted {
    pub stage: String,
    pub job: String,
    /// `joined job J (started by WHO at T)` or `reused pass from T`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// `jobs/check`'s answer.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct CheckStarted {
    pub check: String,
    pub project: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub stages: Vec<StageStarted>,
}

/// `jobs/check-state`'s params.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckRef {
    pub check: Bounded<String, 64>,
}

/// One stage's state: what `jobs check --wait` prints and writes (`summary.txt`'s `STAGE rc=N`).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct StageState {
    pub stage: String,
    pub job: String,
    /// `queued: WHY`, `running on M`, or how it ended (`pass`, `fail`, `infra: WHY`, `stopped`).
    pub state: String,
    /// The exit code once it ended; `no-result` for a stage that never reported (infra).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
    /// The folder on the hub that holds the files its declared `outputs` made (`outputs/` of its job's folder); none: the
    /// stage made none. `jobs check --out` copies it to `OUT/<stage>/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outputs: Option<String>,
    /// What an unfinished stage waits for that only the user ends, each with the command that ends it; empty: it waits for
    /// no one, or it ended. `jobs check --wait` ends when every unfinished stage has one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needs_user: Vec<NeedsUser>,
    /// What the hub says of the stage beside its verdict, one line each, as `jobs check` prints it: its listing failed, no
    /// test matched its filter, its run made no pass record and why, how many tests ran. Empty: nothing to say.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub warnings: Vec<String>,
    /// The phase times of its job, one line for each: `NAME start=EPOCH secs=S.S` (the hub's phases, then its runner's). The
    /// name is any word: a client shows the line and does not match on the name. Empty for a stage that never ran a job.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub phases: Vec<String>,
}

/// One thing a waiting stage needs from the user.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum NeedsUser {
    /// An entry its project's CLASS allow-list lacks: `ratatoskr jobs allow` COMMAND adds it. ENTRY is `CLASS VALUE`.
    Allow { entry: String, command: String },
    /// A machine that refuses it until the user acts: COMMAND ends the refusal, TEXT says why.
    Refused {
        machine: String,
        command: String,
        text: String,
    },
}

/// `jobs/check-state`'s answer.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct CheckState {
    pub check: String,
    /// Every stage ended.
    pub done: bool,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub stages: Vec<StageState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<CheckEnded>,
}

/// `jobs/checks`' params: how many ended checks to list besides the open ones.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChecksParams {
    /// 1 to 200; none: the `jobs.checks-shown` setting.
    #[serde(default)]
    pub limit: Option<u32>,
}

/// How a stage stands in a check's line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum StageWord {
    /// It ended and passed.
    Pass,
    /// It ended red (a failed test or step, a timeout, a stop).
    Red,
    /// It ended for a reason of the machine or the hub, not of the job.
    RedInfra,
    /// It runs.
    Running,
    /// It waits for a machine or for a stage it needs.
    Waiting,
    /// An earlier pass answered it: it did not run.
    Cached,
    /// The check did not ask for it (a stage of the pipeline that it left out, or one a failed stage stopped).
    NotAsked,
}

/// One stage in a check's line (`jobs/checks`).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StageCell {
    pub stage: String,
    /// Its job; none for a stage not asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    pub word: StageWord,
    /// How far a running stage is, whole percent (0 to 99), when its units or tests say it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<u8>,
    /// Seconds it ran, or has run; for a waiting stage, the seconds its history expects; none when nothing says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secs: Option<u64>,
    /// It is on the check's critical path: the chain of stages that sets the time the check takes.
    #[serde(default)]
    pub critical: bool,
}

/// One check in `jobs/checks`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct CheckLine {
    pub check: String,
    /// Who asked for it: the session's id, or `user`.
    pub submitter: String,
    pub project: String,
    /// Seconds since the epoch.
    pub started: u64,
    /// When its last stage ended; none while it is open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<u64>,
    /// The pipeline's stages in order, each with how it stands.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub stages: Vec<StageCell>,
}

/// `jobs/checks`' answer: the open checks, then the last ended ones, newest first.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Checks {
    /// The `jobs` store's place when the lines were read: a client that applies bus changes drops each change at or
    /// below `at.version`.
    pub at: straumr::Cursor,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub checks: Vec<CheckLine>,
}

fn check_checks(p: &ChecksParams) -> Result<(), Error> {
    match p.limit {
        Some(n) if !(1..=200).contains(&n) => Err(invalid("limit", "1 to 200")),
        _ => Ok(()),
    }
}

/// One machine's line in `jobs/status`, from its last `state` frame (the allocator design, 5.6).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct MachineLine {
    pub name: String,
    /// Free for jobs, MiB: the figure of the machine's last `state` frame, exactly (the controller's one formula; below 0
    /// while the growth owed to young jobs is more than what is left). 0 before its first state.
    pub free_mib: i64,
    /// The memory its running jobs need, MiB.
    pub need_mib: u64,
    pub running: u32,
    /// The machine's role (`dedicated`, `shared`), its mode (`present`, `away`) and its controller's state in words
    /// (`filling`, `holding: …`); none before its first state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control: Option<MachineControl>,
    /// The terms of free for jobs (`jobs --wide`); none before its first state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terms: Option<FreeTermsLine>,
    /// Pressure stall, percent (`avg10`): memory, CPU, IO; none for a machine that does not report it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub psi: Option<(f64, f64, f64)>,
    /// The timing island's holder: a job id, or none when it is free (or the machine has no island).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub island: Option<String>,
    /// The disk classes: `(kind, bytes)`.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub disk: Vec<(String, u64)>,
    /// Extra lines under the machine: the filesystem's allocation and its alarm, the guard's and the ladder's state.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub notes: Vec<String>,
    /// The user paused this machine (`runner switch --jobs off`, `runner pause local`): it takes none.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub jobs_off: bool,
}

/// A machine's role, mode and controller state, in words (`shared`, `away`, `filling`).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MachineControl {
    pub role: String,
    pub mode: String,
    pub state: String,
}

/// The terms of a machine's free for jobs, MiB: `available − floor − reserve − owed`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FreeTermsLine {
    pub avail_mib: u64,
    pub floor_mib: u64,
    pub reserve_mib: u64,
    pub owed_mib: u64,
}

/// A waiting job's place in the queue (`jobs --once`): `3rd of 7, oldest first; the head needs 8000 MiB`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WaiterLine {
    pub job: String,
    /// From 1, oldest first.
    pub place: u32,
    pub total: u32,
    /// What the head of the queue needs, MiB (said to everyone behind it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_need_mib: Option<u64>,
    /// The priority the order reads for this job, 1 to 5 (its own, lifted by what waits on it, or promoted by its wait).
    #[serde(default = "default_waiter_priority")]
    pub priority: u8,
    /// The job at the head of the queue (the first in the order), named to everyone behind it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
}

fn default_waiter_priority() -> u8 {
    3
}

/// `jobs/status`'s answer: the live jobs and the machines.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct JobsStatus {
    /// A page of the live jobs, by id.
    #[serde(default, deserialize_with = "null_as_empty")]
    #[schemars(length(max = 500))]
    pub jobs: Vec<super::exec::ExecRow>,
    /// Every machine, whole on each page: one line for each machine of the fleet, at most 256.
    #[serde(default, deserialize_with = "null_as_empty")]
    #[schemars(length(max = 256))]
    pub machines: Vec<MachineLine>,
    /// A page of each waiting job's place.
    #[serde(default, deserialize_with = "null_as_empty")]
    #[schemars(length(max = 500))]
    pub waiters: Vec<WaiterLine>,
    /// The `jobs` store's place when the rows were read: a client that applies bus changes drops each change at or
    /// below `at.version`.
    pub at: straumr::Cursor,
    /// The `cursor` of the next page: the jobs and the waiters each go on where they ended; missing at the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
    /// How many jobs and waiters follow this page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<u64>,
}

/// `jobs/status`'s params: a page of the jobs and of the waiters.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JobsStatusParams {
    /// How many jobs (and, apart, waiters) at most: 1 to [`JOBS_STATUS_MAX_LIMIT`]; [`JOBS_STATUS_DEFAULT_LIMIT`] when
    /// not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `next` of the page before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
}

/// How many jobs `jobs/status` answers in a page when `limit` is not given.
pub const JOBS_STATUS_DEFAULT_LIMIT: u32 = 100;

/// The most jobs that `limit` of `jobs/status` may ask for.
pub const JOBS_STATUS_MAX_LIMIT: u32 = 500;

/// `runners/graph`'s params: the resource graph now, or as it was at a time; or the subgraph around a node.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GraphParams {
    /// Epoch seconds; none: now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    /// A node id (`job:ID`, `slot:desk/1`) or a bare name; only what is within `depth` edges of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub around: Option<Bounded<String, 256>>,
    /// Edges to go from `around` (default 2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth: Option<u32>,
}

/// One node of the resource graph.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GraphNode {
    pub id: String,
    /// runner, slot, job, stage, reservation, lease, cache, image, artifact, disk or waiter.
    pub kind: String,
}

/// One edge of the resource graph.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GraphEdge {
    pub from: String,
    pub to: String,
    /// runs_in, holds, uses, waits_for, stored_on or evicts.
    pub rel: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

/// `runners/graph`'s answer.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct GraphAnswer {
    #[serde(default, deserialize_with = "null_as_empty")]
    pub nodes: Vec<GraphNode>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub edges: Vec<GraphEdge>,
}

/// `runners/why`'s params.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunnerWhyParams {
    pub job: Bounded<String, 64>,
    /// Epoch seconds; none: now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
}

/// `runners/why`'s answer: the wait chain to its root, a line a step.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct RunnerWhy {
    #[serde(default, deserialize_with = "null_as_empty")]
    pub lines: Vec<String>,
}

/// `runners/uses`'s params: a path, an image, a cache or an artifact, by node id or bare name.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunnerUsesParams {
    pub item: Bounded<String, 256>,
}

/// `runners/uses`'s answer: who holds or uses it, a line each.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct RunnerUses {
    #[serde(default, deserialize_with = "null_as_empty")]
    pub holders: Vec<String>,
}

/// `runners/switch`'s params: the laptop's own switches (Task 33).
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SwitchParams {
    /// Jobs may start on battery (their runs are flagged); true is the product default, false pauses them until mains power.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub battery_ok: Option<bool>,
    /// The laptop-only mode: heavy jobs may run here for this many minutes (at most 1440); 0 ends it now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heavy_for_min: Option<u32>,
    /// This machine takes jobs (true, the default) or none: with false every job waits for a runner, and a job fixed to
    /// this machine waits with the word that names the switch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jobs: Option<bool>,
}

/// `runners/switch`'s answer: the switches now.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Switches {
    pub battery_ok: bool,
    /// This machine takes jobs; false: the user paused it (`runner switch --jobs off`, `runner pause local`).
    pub jobs: bool,
    /// The laptop-only mode's end (epoch seconds), when it is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heavy_until: Option<u64>,
    /// This machine's role, its current mode and its controller's state (its own runner's last state frame); none
    /// before the first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control: Option<MachineControl>,
}

/// One step of a wait chain.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WhyStep {
    pub job: String,
    /// In words: `waits for job J`, `needs 2048 MiB …`, `joined job J (started by …)`, `runs on M`.
    pub text: String,
    /// Seconds to its expected end, from history; none: unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eta_s: Option<u64>,
}

/// Why a job ended, as data (`kind` names the case; the other fields are that case's own). The one map from the job
/// store's end is `leidangr::runners::job::end_reason`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "kebab-case")]
#[schemars(transform = crate::cap::lists_256)]
pub enum EndReason {
    /// It ran to its end and passed.
    Passed,
    /// Step STEP of STEPS ended with EXIT (or SIGNAL).
    StepFailed {
        step: u32,
        steps: u32,
        exit: Option<i32>,
        signal: Option<i32>,
    },
    /// The download step of a fetch artifact failed; HOSTS are the hosts its network reaches.
    FetchFailed {
        hosts: Vec<String>,
        step: u32,
        steps: u32,
        exit: Option<i32>,
    },
    /// Its tests ran and FAILED of RAN did not pass; FIRST names the first failing tests.
    TestsFailed {
        ran: u32,
        failed: u32,
        first: Vec<String>,
    },
    /// The machine or the hub failed it, not the job: CLASS is the short name (`setup`, `proxy`, `stuck`), DETAIL the words.
    Infra { class: String, detail: String },
    /// It ran past its time box of LIMIT_S seconds.
    TimedOut { limit_s: u64 },
    /// BY stopped it.
    Stopped { by: String },
    /// A job it needs ended VERDICT, not passed.
    NeedFailed { job: String, verdict: String },
    /// No machine can take it.
    NoMachine,
    /// An artifact it uses (INPUT) could not be made: its download or build, job JOB, failed. LAST is the last line of
    /// that job's output, when it left one.
    InputFailed {
        input: String,
        job: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last: Option<String>,
    },
    /// It waited past its limit of LIMIT_S seconds.
    WaitedPast { limit_s: u64 },
    /// The user denied its card.
    Denied,
    /// Its runner went, and it could not run again.
    RunnerLost { runner: String },
    /// The hub restarted while it ran here, and its unit was gone.
    HubRestarted,
    /// It ran out of memory, and no larger attempt was left.
    Oom,
}

/// How an ended job ended: the typed reason, when, and the last lines of its log.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct JobEnd {
    pub reason: EndReason,
    /// Seconds since the epoch.
    pub at: u64,
    /// The last lines of its log (at most 20, at most 4 KiB).
    #[serde(default, deserialize_with = "null_as_empty")]
    pub log_tail: Vec<String>,
    /// What the job's compiler cache did for it; none: the job has no cache with stats, or the cache did nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHits>,
}

/// What a job's compiler cache did for it, in an ended job's row (`jobs/why`, `exec/get`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CacheHits {
    /// The compile steps the cache answered.
    pub hits: u64,
    /// The compile steps it did not have.
    pub misses: u64,
    /// `hits` of both, in whole percent (0 to 100, rounded).
    pub rate_pct: u8,
}

/// `jobs/why`'s answer: the job, then what it waits for, to the end of the chain; for a job that ended, its end.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Why {
    #[serde(default, deserialize_with = "null_as_empty")]
    pub steps: Vec<WhyStep>,
    /// How the job ended; none while it waits or runs, and for a job the hub does not know.
    #[serde(default)]
    pub end: Option<JobEnd>,
    /// Since when a running job has been quiet: no CPU, no output and no test progress for `jobs.quiet-minutes`
    /// (seconds since the epoch); none: it is not quiet, or it does not run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_since: Option<u64>,
}

/// How far a test run is (`jobs/tests`, and the `jobs/tests` event): what the job's runner read from the tool's output.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct TestProgress {
    /// The tests that ended.
    #[serde(default)]
    pub ran: u32,
    /// How many the run will start; none until the tool says it.
    #[serde(default)]
    pub total: Option<u32>,
    /// The ended tests that did not pass.
    #[serde(default)]
    pub failed: u32,
    /// The tests the run left out.
    #[serde(default)]
    pub skipped: u32,
    /// The tests started and not ended, that the tool names.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub running: Vec<RunningTest>,
}

/// A test that has started and not ended.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunningTest {
    pub name: String,
    /// When it was first seen running, milliseconds since the epoch on the runner's clock.
    pub since_ms: u64,
    /// The tool calls it slow.
    #[serde(default)]
    pub slow: bool,
    /// The attempt it is on, when it is a retry (2 is the first retry).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<u32>,
}

/// A running job's test counts, in its row (`jobs/status`, `exec/get`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TestCounts {
    pub ran: u32,
    /// None until the tool says how many tests there are.
    #[serde(default)]
    pub total: Option<u32>,
    pub failed: u32,
    pub skipped: u32,
}

/// `jobs/tests/subscribe`'s and `jobs/tests/unsubscribe`'s params: the jobs whose test progress the connection hears
/// (`jobs/tests` events); none: every running job.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TestsSubscribe {
    #[serde(default, deserialize_with = "null_as_empty")]
    pub ids: Vec<Bounded<String, 64>>,
}

/// `jobs/reads`' params: the job, and one unit of it (none: every unit).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadsParams {
    pub id: Bounded<String, 64>,
    #[serde(default)]
    pub unit: Option<Bounded<String, 256>>,
}

/// What one passed unit's recording gave: a record, or why it has none.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct UnitReadsRow {
    pub unit: String,
    /// Whether the unit has a record (a manifest): it is then left out of the next job whose tree holds it.
    pub recorded: bool,
    /// How many entries its manifest holds (0 without a record).
    pub entries: u64,
    /// What the recorder lost for it, as `REASON` or `REASON PATH`.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub losses: Vec<String>,
    /// The calls the recorder could not answer in time.
    pub aborted: u64,
    /// The rule that makes the unit green: `manifest` (its manifest holds at a tree) or `tree-pass` (the unit can never
    /// be recorded, and it passed at exactly this tree). None: the unit is not green by a record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub green_by: Option<String>,
}

/// `jobs/reads`' answer.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Reads {
    /// How the stage's recording ended, in words; none: the job made no recording.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub units: Vec<UnitReadsRow>,
    /// The calls the recorder answered, by kind, as `(kind, count)`, sorted by kind.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub counts: Vec<(String, u64)>,
    /// The histogram of its answer times: `(upper bound in ns, count)`.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub answer_ns: Vec<(u64, u64)>,
}

/// `jobs/tests`' params: the job to read.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TestsParams {
    pub id: Bounded<String, 64>,
}

/// `jobs/tests`' answer: the job's test progress as its runner last told it; none when the job does not run, or its
/// stage names no test-output reader.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TestsAnswer {
    pub progress: Option<TestProgress>,
}

/// `jobs/tests/subscribe`'s answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TestsSubscribed {
    pub subscribed: bool,
}

/// `jobs/tests/unsubscribe`'s answer: whether the connection had a subscription.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TestsUnsubscribed {
    pub was: bool,
}

/// The `jobs/tests` event: job's test progress, after each change.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TestsEvent {
    pub job: String,
    pub progress: TestProgress,
}

/// `jobs/history`'s params: a job name (a stage's), as its history key says it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HistoryParams {
    pub job: Bounded<String, 256>,
}

/// One machine's expected figures for a job name, from its recent runs.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HistoryLine {
    pub machine: String,
    pub runs: u32,
    pub minutes: f64,
    /// The p95 of its peak memory, MiB, the figure admission uses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_p95_mib: Option<u64>,
    /// The highest peak memory of any of its runs, MiB (a limit is set above this, never above the p95).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_max_mib: Option<u64>,
    /// The median wall time of its last 10 ended runs, minutes: the usual time an alert rule compares a run with; none
    /// with fewer than 3 runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p50_minutes: Option<f64>,
}

/// `jobs/history`'s answer.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct History {
    /// One line for each machine of the fleet: at most 256 (small by nature, bounded by the fleet, not by the history).
    #[serde(default, deserialize_with = "null_as_empty")]
    #[schemars(length(max = 256))]
    pub lines: Vec<HistoryLine>,
}

/// `jobs/peaks`'s params: one job's memory peaks, or every job's, biggest first, a page at a time; only those over
/// `over_mib`.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PeaksParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<Bounded<String, 64>>,
    /// How many lines at most: 1 to [`PEAKS_MAX_LIMIT`]; [`PEAKS_DEFAULT_LIMIT`] when not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `next` of the page before; the same `job` and `over_mib` must come with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
    /// Only the units whose peak is above this many MiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub over_mib: Option<u64>,
}

/// One process kind's peak in one job.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PeakLine {
    pub job: String,
    pub comm: String,
    pub unit: String,
    pub peak_mib: u64,
}

/// How many lines `jobs/peaks` answers when `limit` is not given.
pub const PEAKS_DEFAULT_LIMIT: u32 = 200;

/// The most lines `limit` may ask for (a page also stops at the reply budget).
pub const PEAKS_MAX_LIMIT: u32 = 1000;

/// `jobs/peaks`'s answer, the biggest first: one page, the cursor of the next, and how many lines follow.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Peaks {
    #[serde(default, deserialize_with = "null_as_empty")]
    pub lines: Vec<PeakLine>,
    /// The `cursor` of the next page; missing at the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
    /// How many lines follow this page (ask fewer with `over_mib`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<u64>,
}

/// `jobs/pin`'s params: an item of a runner's register, or an artifact key, kept (ON) or let go; without an `id` the
/// pins are only listed.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JobsPinParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<Bounded<String, 512>>,
    #[serde(default = "yes")]
    pub on: bool,
}

fn yes() -> bool {
    true
}

/// `jobs/pin`'s answer: every pin now.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Pins {
    #[serde(default, deserialize_with = "null_as_empty")]
    pub pins: Vec<String>,
}

/// `jobs/artifacts`' params: only this kind (`image` or `command`).
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArtifactsParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<Bounded<String, 32>>,
}

/// One artifact: its key, kind, size, holder (the runner it is on) and last use.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArtifactLine {
    pub key: String,
    pub kind: String,
    pub name: String,
    pub bytes: u64,
    /// The runner that holds it; empty while it is being built.
    pub holder: String,
    /// Seconds since the epoch.
    pub last_use: u64,
    pub pinned: bool,
}

/// `jobs/artifacts`' answer.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Artifacts {
    #[serde(default, deserialize_with = "null_as_empty")]
    pub artifacts: Vec<ArtifactLine>,
}

/// `jobs/retire`'s params: worktrees (by folder name) the user is done with; the queue lets go of what it holds for
/// each (the register's slots and the pins on them).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RetireParams {
    pub paths: Bounded<Vec<AbsPath>, 64>,
}

/// `jobs/retire`'s answer: the slot items released.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Retired {
    pub released: u32,
}

/// `jobs/green`'s params: a worktree, or a commit frozen from the repository directly (one of the two); with `run`,
/// the stages with a missing record are submitted (a plain, cached check) and the hub asks again.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GreenParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<AbsPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<Bounded<String, 64>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub run: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<Bounded<String, 64>>,
    /// Whose passes answer: the gate's (the default; the gate's stages are read from the base commit) or the author's
    /// own (`--role author`; the stages the check of the tip would run).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<CheckRole>,
}

/// One gate unit without a usable pass record (`unit` is empty for a stage that lists none).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GreenMissing {
    pub stage: String,
    pub unit: String,
}

/// `jobs/green`'s answer: what is still missing (none: green) and the stages `run` submitted.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct GreenAnswer {
    #[serde(default, deserialize_with = "null_as_empty")]
    pub missing: Vec<GreenMissing>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub ran: Vec<String>,
    /// The traced stages whose units are missing because no runner has told its key facts yet.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub no_facts: Vec<String>,
    /// The units that are green by the whole-tree pass, not by a manifest: they can never be recorded, and each passed
    /// at exactly this tree.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub by_tree: Vec<GreenMissing>,
}

/// `jobs/output`'s params: the worktree, the stage, and whose pass answers (the author's own by default, as the check of
/// the tip would run it).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OutputParams {
    pub worktree: AbsPath,
    pub stage: Bounded<String, 64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<CheckRole>,
}

/// `jobs/output`'s answer: the job whose pass answers the stage at the tree, and the folder of the files it returned
/// (the stage's `outputs`).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OutputAnswer {
    pub job: String,
    pub path: String,
}

/// `jobs/records-prune`'s answer: how many pass records went.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecordsPruned {
    pub pruned: u32,
}

/// `jobs/records-forget`'s params: the stage's name as the project file spells it, and the project (a project id) to
/// limit it to (none: every project that has a stage of this name).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecordsForgetParams {
    pub stage: Bounded<String, 64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<Bounded<String, 64>>,
}

/// What `jobs/records-forget` removed for one project: the pass rows, and the recorded manifests that are the passes of
/// a traced stage.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgottenProject {
    pub project: String,
    pub passes: u32,
    pub manifests: u32,
}

/// `jobs/records-forget`'s answer: one row for each project that has the stage. A hub holds at most
/// [`FORGOTTEN_PROJECTS_MAX`] projects with jobs, the same bound that `jobs/audit` uses for its rows.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecordsForgotten {
    #[schemars(length(max = 1000))]
    pub projects: Vec<ForgottenProject>,
}

/// The most rows `jobs/records-forget` answers (the schema's `maxItems` of `projects`).
pub const FORGOTTEN_PROJECTS_MAX: usize = 1000;

/// The levels a series is about, from the whole machine down to one job (`hofr::telemetry::Level`).
pub const TELEMETRY_LEVELS: [&str; 4] = ["runner", "slot", "reservation", "job"];
/// The widest span `runners/telemetry/range` answers.
pub const TELEMETRY_SPAN_MS: u64 = 366 * 86_400_000;

/// `runners/telemetry/subscribe`'s params: this connection hears LEVEL's samples of runner RUNNER (IDS: only those
/// ids, none: all) every EVERY_MS at most (0: the runner's store rate; never below its `live_min_ms`).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TelemetrySubscribe {
    pub runner: Id,
    pub level: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub ids: Vec<String>,
    #[serde(default)]
    pub every_ms: u64,
}

/// `runners/telemetry/subscribe`'s answer: the stream's id, which every `runners-telemetry` event carries.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TelemetryWatching {
    pub watch: u64,
    pub runner: Id,
    pub level: String,
    pub every_ms: u64,
}

/// `runners/telemetry/range`'s params: runner RUNNER's stored history of LEVEL (IDS, none: all) from FROM to TO (epoch
/// ms), in STEP_MS points (0: as stored).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TelemetryRange {
    pub runner: Id,
    pub level: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub ids: Vec<String>,
    pub from: u64,
    pub to: u64,
    #[serde(default)]
    pub step_ms: u64,
    /// How many points one series holds at most in the window: 1 to [`TELEMETRY_LIMIT_MAX`] (the cap of `points`);
    /// [`TELEMETRY_LIMIT_DEFAULT`] when not given.  The answer is the window from FROM (or from the cursor) that holds at
    /// most that many points in every series and at most half of the reply budget in all; `next` is where the next
    /// window starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `next` of the window before; the same params (but `limit`) must come with it.  It holds the next window's
    /// start, which stands in for FROM.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
}

/// How many points a series holds in a window of `runners/telemetry/range` when `limit` is not given.
pub const TELEMETRY_LIMIT_DEFAULT: u32 = 1024;

/// The most points `limit` of `runners/telemetry/range` may ask for: the cap of a series' `points`.
pub const TELEMETRY_LIMIT_MAX: u32 = TELEMETRY_POINTS_MAX as u32;

/// One metric's value in a reading.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TelemetryValue {
    /// `cpu`, `mem_mib`, `psi_mem`, `free_for_jobs_mib`, …
    pub metric: String,
    pub value: f64,
}

/// One reading: the values of one id at one level at one instant.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TelemetrySample {
    pub at_ms: u64,
    pub level: String,
    pub id: String,
    pub values: Vec<TelemetryValue>,
}

/// A moment on the timeline: `admitted`, `waited`, `paused`, `resumed`, `killed`, `stage-start`, `stage-end`, `evicted`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TelemetryMarker {
    pub at_ms: u64,
    pub id: String,
    pub kind: String,
    pub detail: String,
}

/// One stored point: the window starting at T, with every sample's extremes kept.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TelemetryPoint {
    pub t: u64,
    pub min: f64,
    pub max: f64,
    pub mean: f64,
    pub last: f64,
}

/// One metric of one id over time.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TelemetrySeries {
    pub level: String,
    pub id: String,
    pub metric: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    #[schemars(length(max = 4096))]
    pub points: Vec<TelemetryPoint>,
}

/// `runners/telemetry/range`'s answer.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TelemetryHistory {
    /// At most 2048: 256 ids (the most a request names) of up to 8 metrics each.
    #[serde(default, deserialize_with = "null_as_empty")]
    #[schemars(length(max = 2048))]
    pub series: Vec<TelemetrySeries>,
    #[serde(default, deserialize_with = "null_as_empty")]
    #[schemars(length(max = 1000))]
    pub markers: Vec<TelemetryMarker>,
    /// The `cursor` of the next window, which starts at the first instant this one left out; missing when the window
    /// holds all that is left up to TO.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
}

/// The most points one series of a [`TelemetryHistory`] holds (the `maxItems` of `points`).
pub const TELEMETRY_POINTS_MAX: usize = 4096;

/// The most markers a [`TelemetryHistory`] holds (the `maxItems` of `markers`).
pub const TELEMETRY_MARKERS_MAX: usize = 1000;

impl TelemetryHistory {
    /// This history cut to the window that starts at its first instant and ends before the first instant that would
    /// pass a bound: MAX_POINTS points in one series, [`TELEMETRY_MARKERS_MAX`] markers, or BUDGET bytes of JSON in all.
    /// An instant is never split, and the first one is always kept (a window is never empty while the history is not).
    /// The second value is the start of the next window, the first instant left out; none when nothing is left out.
    pub fn cut_window(mut self, max_points: usize, budget: usize) -> (Self, Option<u64>) {
        fn size<T: Serialize>(v: &T) -> usize {
            serde_json::to_string(v).map_or(0, |s| s.len())
        }
        for s in &mut self.series {
            s.points.sort_by_key(|p| p.t);
        }
        self.markers.sort_by_key(|m| m.at_ms);
        let mut times: Vec<u64> = self
            .series
            .iter()
            .flat_map(|s| s.points.iter().map(|p| p.t))
            .chain(self.markers.iter().map(|m| m.at_ms))
            .collect();
        times.sort_unstable();
        times.dedup();
        let mut taken = vec![0usize; self.series.len()];
        let (mut marks, mut bytes) = (0usize, 0usize);
        let mut cut = None;
        for (n, &t) in times.iter().enumerate() {
            let mut fits = true;
            let mut add = 0usize;
            let mut now = taken.clone();
            for (i, s) in self.series.iter().enumerate() {
                while let Some(p) = s.points.get(now[i]).filter(|p| p.t <= t) {
                    add += size(p);
                    now[i] += 1;
                }
                fits &= now[i] <= max_points;
            }
            let mut now_marks = marks;
            while let Some(m) = self.markers.get(now_marks).filter(|m| m.at_ms <= t) {
                add += size(m);
                now_marks += 1;
            }
            fits &= now_marks <= TELEMETRY_MARKERS_MAX && bytes + add <= budget;
            if n > 0 && !fits {
                cut = Some(t);
                break;
            }
            (taken, marks, bytes) = (now, now_marks, bytes + add);
        }
        if let Some(t) = cut {
            for s in &mut self.series {
                s.points.retain(|p| p.t < t);
            }
            self.markers.retain(|m| m.at_ms < t);
        }
        (self, cut)
    }
}

/// The event `runners-telemetry`: a batch of a stream's samples and markers.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TelemetryBatch {
    pub watch: u64,
    pub runner: Id,
    /// The rate the runner settled on.
    pub every_ms: u64,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub samples: Vec<TelemetrySample>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub markers: Vec<TelemetryMarker>,
}

fn check_level(level: &str) -> Result<(), Error> {
    if TELEMETRY_LEVELS.contains(&level) {
        Ok(())
    } else {
        Err(invalid("level", "runner, slot, reservation or job"))
    }
}

fn check_telemetry_subscribe(p: &TelemetrySubscribe) -> Result<(), Error> {
    check_level(&p.level)?;
    if p.every_ms > 3_600_000 {
        return Err(invalid("every_ms", "at most an hour"));
    }
    if p.ids.len() > 256 {
        return Err(invalid("ids", "at most 256 ids"));
    }
    Ok(())
}

fn check_telemetry_range(p: &TelemetryRange) -> Result<(), Error> {
    check_level(&p.level)?;
    if p.from >= p.to {
        return Err(invalid("to", "after from"));
    }
    if p.to - p.from > TELEMETRY_SPAN_MS {
        return Err(invalid("to", "at most 366 days after from"));
    }
    if p.ids.len() > 256 {
        return Err(invalid("ids", "at most 256 ids"));
    }
    Ok(())
}

/// The IO limit is a percent: 1 to 100.
fn check_io_pct(io_pct: Option<u64>) -> Result<(), Error> {
    match io_pct {
        Some(n) if !(1..=100).contains(&n) => Err(invalid("io_pct", "1 to 100")),
        _ => Ok(()),
    }
}

/// The reserve for the user: memory is 0 or at least 1024 MiB, threads at most 4096 (the registry checks the rest, with
/// the machine's size).
fn check_reserve(mib: Option<u64>, threads: Option<u32>) -> Result<(), Error> {
    match (mib, threads) {
        (Some(n), _) if n != 0 && n < 1024 => Err(invalid("reserve_mib", "0, or at least 1024")),
        (_, Some(n)) if n > 4096 => Err(invalid("reserve_threads", "at most 4096")),
        _ => Ok(()),
    }
}

/// Each pin is a fingerprint as `ssh-keygen -l` prints a SHA-256 one: `SHA256:` and 43 base64 characters, at most 16.
fn check_pin(pin: &[Bounded<String, 64>]) -> Result<(), Error> {
    if pin.len() > 16 {
        return Err(invalid("pin", "at most 16 fingerprints"));
    }
    for p in pin {
        let fingerprint = p.as_str().strip_prefix("SHA256:").is_some_and(|b| {
            b.len() == 43
                && b.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'+' || c == b'/')
        });
        if !fingerprint {
            return Err(invalid(
                "pin",
                "a SHA-256 fingerprint: SHA256: and 43 base64 characters, as ssh-keygen -l prints it",
            ));
        }
    }
    Ok(())
}

fn check_add(p: &AddParams) -> Result<(), Error> {
    check_io_pct(p.io_pct)?;
    check_reserve(p.reserve_mib, p.reserve_threads)?;
    check_pin(&p.pin)
}

fn check_probe_host(p: &ProbeParams) -> Result<(), Error> {
    check_pin(&p.pin)
}

fn check_set(p: &SetParams) -> Result<(), Error> {
    check_io_pct(p.io_pct)?;
    check_reserve(p.reserve_mib, p.reserve_threads)
}

fn check_remove(p: &RemoveParams) -> Result<(), Error> {
    if p.confirm {
        Ok(())
    } else {
        Err(invalid(
            "confirm",
            "removing a runner deletes its folder: send confirm: true",
        ))
    }
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "runners/list", RunnersList(Empty) -> Runners,
            size: Small,
            classes: [User], writes: false, served_by: Runners,
            doc: "the runners: each with its trust, role, load, jobs and, when it is out of rotation, why",
        ),
        method!(
            "runners/probe-host", RunnersProbeHost(ProbeParams) -> Probed,
            size: Small,
            classes: [User], writes: false, served_by: Runners,
            doc: "what applies to a host's connection (ssh -G under the generated config) and what the host is, or everything the runner contract finds missing, each with its fix; the host is not recorded. A host that the user's known_hosts does not know answers its host keys (host_keys, host_key unconfirmed) and nothing more until the user confirms a fingerprint with pin; a key that differs from the user's known_hosts is refused with both fingerprints",
            check: check_probe_host,
        ),
        method!(
            "runners/add", RunnersAdd(AddParams) -> Runner,
            size: Small,
            classes: [User], writes: true, served_by: Runners,
            doc: "a host made a runner: probe and the contract, the bundle for its architecture copied, images pulled, benched, recorded; the hub's own machine is refused. A host key that the user's known_hosts does not know is refused until the user confirms its fingerprint with pin; the confirmed keys are recorded and pinned (the hub never asks)",
            check: check_add,
        ),
        method!(
            "runners/check", RunnersCheck(ByName) -> Runner,
            size: Small,
            classes: [User], writes: true, served_by: Runners,
            doc: "a runner's health check now: its probe and contract, a canary job, the clock",
        ),
        method!(
            "runners/bench", RunnersBench(ByName) -> Runner,
            size: Small,
            classes: [User, Agent], writes: true, served_by: Runners,
            doc: "a runner benched again: the reference workload under the runner's caps; the user's connection, or an agent's session that the matrix row runner.bench lets through (never by default)",
        ),
        method!(
            "runners/upgrade", RunnersUpgrade(ByName) -> Runner,
            size: Small,
            classes: [User], writes: true, served_by: Runners,
            doc: "a runner given the hub's own bundle now (every link does this when the bundle differs): copied, recorded, and serve started again from it, its features and role kept; a failed copy leaves the old one running and says why",
        ),
        method!(
            "runners/set", RunnersSet(SetParams) -> Runner,
            size: Small,
            classes: [User], writes: true, served_by: Runners,
            doc: "a runner's trust, role, accept or reserve changed; the linked runner gets a machine frame, with no restart",
            check: check_set,
        ),
        method!(
            "runners/disk", RunnersDisk(DiskParams) -> Disks,
            size: Small,
            classes: [User, Agent], writes: false, served_by: Runners,
            doc: "each runner's disk as it last reported it: free, total, what drgnx keeps, the owner's quota, btrfs's unallocated, the use per kind and every item with its state",
        ),
        method!(
            "runners/disk/why", RunnersDiskWhy(DiskWhyParams) -> DiskWhy,
            size: Small,
            classes: [User, Agent], writes: false, served_by: Runners,
            doc: "why one item on a runner's disk is in its state: the state with its reason, the step and the setting that planned it, a refusal, and the settings that name it",
        ),
        method!(
            "runners/net", RunnersNet(NetParams) -> Nets,
            size: Small,
            classes: [User], writes: false, served_by: Runners,
            doc: "each runner's network facts as its last probe read them: its interfaces with kind, MTU, state, addresses (each with its class) and the overlay tool the name suggests, and notes on what the facts say; facts only, nothing is changed",
        ),
        method!(
            "runners/reclaim", RunnersReclaim(ReclaimParams) -> Reclaimed,
            size: Small,
            classes: [User], writes: false, served_by: Runners,
            doc: "a runner's items past their age and not pinned or in use ordered removed (dry_run: only listed); each is re-checked on the runner first",
        ),
        method!(
            "runners/pin", RunnersPin(PinParams) -> bool,
            size: Small,
            classes: [User], writes: false, served_by: Runners,
            doc: "an item on a runner's disk kept (on) or let go: a pinned item goes only to the owner's quota",
        ),
        method!(
            "runners/telemetry/subscribe", RunnersTelemetrySubscribe(TelemetrySubscribe) -> TelemetryWatching,
            size: Small,
            classes: [User], writes: false, served_by: Runners,
            doc: "this connection hears a runner's resource samples (runner, slot, reservation or job level) as `runners-telemetry` events, every every_ms at most and never faster than the runner's live_min_ms, while it stays connected",
            check: check_telemetry_subscribe,
        ),
        method!(
            "runners/telemetry/range", RunnersTelemetryRange(TelemetryRange) -> TelemetryHistory,
            size: Paged { default: TELEMETRY_LIMIT_DEFAULT, max: TELEMETRY_LIMIT_MAX },
            classes: [User], writes: false, served_by: Runners,
            doc: "a runner's stored resource history of one level between two times, in points that keep each window's min, max, mean and last, with the markers (admitted, waited, paused, killed, evicted) on the same timeline; paged by time window (limit points a series, cursor, next): a window that would pass its bounds is cut and next says where the next one starts",
            check: check_telemetry_range,
        ),
        method!(
            "runners/feature", RunnersFeature(FeatureParams) -> Runner,
            size: Small,
            classes: [User], writes: true, served_by: Runners,
            doc: "a container feature (sandbox, udmabuf, render, kvm) allowed or not on a runner, for one project's jobs; offered only while the runner is mine",
        ),
        method!(
            "runners/unbench", RunnersUnbench(ByName) -> Runner,
            size: Small,
            classes: [User, Agent], writes: true, served_by: Runners,
            doc: "a runner back in rotation, with no strikes; the user's connection, or an agent's session that the matrix row runner.bench lets through (never by default)",
        ),
        method!(
            "runners/pause", RunnersPause(ByName) -> Runner,
            size: Small,
            classes: [User, Agent], writes: true, served_by: Runners,
            doc: "a runner paused (local: this machine): no new job is placed there, its running jobs end as they would, and its health checks wait; kept in its runner record, so a hub restart keeps it; the user's connection, or an agent's session that the matrix row runner.switch lets through (never by default)",
        ),
        method!(
            "runners/resume", RunnersResume(ByName) -> Runner,
            size: Small,
            classes: [User, Agent], writes: true, served_by: Runners,
            doc: "a paused runner takes jobs again and its health check is due at once; the user's connection, or an agent's session that the matrix row runner.switch lets through (never by default)",
        ),
        method!(
            "runners/remove", RunnersRemove(RemoveParams) -> Removed,
            size: Small,
            classes: [User], writes: true, served_by: Runners,
            doc: "a runner removed: our units and containers there stopped, its folder deleted (confirm: true)",
            check: check_remove,
        ),
        method!(
            "runners/keys", RunnersKeys(KeysParams) -> bool,
            size: Small,
            classes: [User], writes: false,
            doc: "job keys to the hub's memory (never a file), sent to the runners' jobs that name them",
        ),
        method!(
            "runners/keys-held", RunnersKeysHeld(Empty) -> KeyNames,
            size: Small,
            classes: [User], writes: false,
            doc: "the job keys the hub holds (names only)",
        ),
        method!(
            "jobs/check", JobsCheck(CheckParams) -> CheckStarted,
            size: Small,
            classes: [User, Agent], writes: false, served_by: Runners,
            doc: "a check of a worktree started: the stages of the project file (or its pipelines) as jobs, the tree frozen once; a job another check already runs on the same tree is joined, a pass of the author's own reused. role gate: the user's connections only",
        ),
        method!(
            "jobs/check-state", JobsCheckState(CheckRef) -> CheckState,
            size: Small,
            classes: [User, Agent], writes: false, served_by: Runners,
            doc: "where a check stands: each stage's state and, once every stage ended, the check's end",
        ),
        method!(
            "jobs/checks", JobsChecks(ChecksParams) -> Checks,
            size: Small,
            classes: [User, Agent], writes: false, served_by: Runners,
            doc: "the open checks and the last ended ones (limit 1 to 200, default the jobs.checks-shown setting), newest first: each with its stages in order, how each stands (pass, red, red-infra, running with its percent, waiting, cached, not asked), the seconds, and the critical path",
            check: check_checks,
        ),
        method!(
            "jobs/status", JobsStatus(JobsStatusParams) -> JobsStatus,
            size: Paged { default: JOBS_STATUS_DEFAULT_LIMIT, max: JOBS_STATUS_MAX_LIMIT },
            classes: [User, Agent], writes: false, served_by: Runners,
            doc: "the live jobs with what each waits for (a page of jobs and of waiters at a time: limit, cursor; next and remaining in the answer), and each machine's free memory, pressure, reservations, island holder and disk classes (whole on each page, at most 256 machines)",
        ),
        method!(
            "jobs/reads", JobsReads(ReadsParams) -> Reads,
            size: Small,
            classes: [User, Agent], writes: false, served_by: Runners,
            doc: "what a job's recording gave for each passed unit of a traced stage: a record (a manifest, with its entry count) or why it has none (what the recorder lost, with the paths), and the calls it could not answer in time; then the recorder's calls by kind and its answer-time histogram; invalid-params for a job the hub does not know",
        ),
        method!(
            "jobs/why", JobsWhy(super::exec::ById) -> Why,
            size: Small,
            classes: [User, Agent], writes: false, served_by: Runners,
            doc: "what a job waits for, followed through the jobs it needs to the end of the chain, with the expected time of each",
        ),
        method!(
            "jobs/tests", JobsTests(TestsParams) -> TestsAnswer,
            size: Small,
            classes: [User, Agent], writes: false, served_by: Runners,
            doc: "how far a running job's tests are, as its runner last told it: the counts, the total when the tool says it, and the running tests that the tool names (slow ones, retries); none for a job that does not run or whose stage names no test-output reader",
        ),
        method!(
            "jobs/tests/subscribe", JobsTestsSubscribe(TestsSubscribe) -> TestsSubscribed,
            size: Small,
            classes: [User], writes: false, served_by: Runners,
            doc: "the connection hears the test progress of the named jobs (none named: every running job) as `jobs/tests` events, each change once, at most one a second for a job; a slow connection gets the latest state of each job, never an old one",
        ),
        method!(
            "jobs/tests/unsubscribe", JobsTestsUnsubscribe(TestsSubscribe) -> TestsUnsubscribed,
            size: Small,
            classes: [User], writes: false, served_by: Runners,
            doc: "the connection no longer hears the test progress of the named jobs (none named: of any); the answer says whether it had a subscription",
        ),
        method!(
            "jobs/history", JobsHistory(HistoryParams) -> History,
            size: Small,
            classes: [User, Agent], writes: false, served_by: Runners,
            doc: "a job name's expected minutes and p95 memory on each machine, from its recent runs",
        ),
        method!(
            "jobs/peaks", JobsPeaks(PeaksParams) -> Peaks,
            size: Paged { default: PEAKS_DEFAULT_LIMIT, max: PEAKS_MAX_LIMIT },
            classes: [User, Agent], writes: false, served_by: Runners,
            doc: "the biggest processes by memory peak, by command and the unit they work on (a crate, a source file), of one job or of every job a runner ran, a page at a time (limit, cursor; next and remaining in the answer); only those over over_mib",
        ),
        method!(
            "jobs/pin", JobsPin(JobsPinParams) -> Pins,
            size: Small,
            classes: [User, Agent], writes: false, served_by: Runners,
            doc: "a register item or an artifact key kept through the disk guard (or let go); without an id the pins are listed. The user's connection only",
        ),
        method!(
            "jobs/artifacts", JobsArtifacts(ArtifactsParams) -> Artifacts,
            size: Small,
            classes: [User, Agent], writes: false, served_by: Runners,
            doc: "the artifacts the hub knows: key, kind, size, holder and last use",
        ),
        method!(
            "jobs/retire", JobsRetire(RetireParams) -> Retired,
            size: Small,
            classes: [User], writes: false, served_by: Runners,
            doc: "the register's slots of retired worktrees released; the user's connection only",
        ),
        method!(
            "jobs/green", JobsGreen(GreenParams) -> GreenAnswer,
            size: Small,
            classes: [User, Agent], writes: false, served_by: Runners,
            doc: "whether every unit of the project file's gate stages has a pass record at a tree (a worktree, or a commit frozen from the repository): the missing units, and with run the stages submitted for them",
        ),
        method!(
            "jobs/output", JobsOutput(OutputParams) -> OutputAnswer,
            size: Small,
            classes: [User, Agent], writes: false, served_by: Runners,
            doc: "the files a stage returned (its `outputs`) in the job whose pass answers the stage at a tree's key: the folder that holds them, or an error that says which command makes a pass",
        ),
        method!(
            "jobs/records-prune", JobsRecordsPrune(Empty) -> RecordsPruned,
            size: Small,
            classes: [User], writes: false, served_by: Runners,
            doc: "the pass records unused for 14 days dropped now (the hub also does it daily); the user's connection only",
        ),
        method!(
            "jobs/records-forget", JobsRecordsForget(RecordsForgetParams) -> RecordsForgotten,
            size: Small,
            classes: [User], writes: false, served_by: Runners,
            doc: "the pass records and recorded manifests of every stage of this name dropped, for one project or all that the hub knows (by the jobs it kept), with the count for each project; an error when no job of such a stage is known; the user's connection only",
        ),
        method!(
            "runners/graph", RunnersGraph(GraphParams) -> GraphAnswer,
            size: Small,
            classes: [User, Agent], writes: false, served_by: Runners,
            doc: "the runners' resource graph: runner, slot, job, stage, reservation, lease, cache, image, artifact and disk nodes with their runs_in, holds, uses, waits_for, stored_on and evicts edges, now or at a past time (rebuilt from the kept events), or the subgraph around a node",
        ),
        method!(
            "runners/why", RunnersWhy(RunnerWhyParams) -> RunnerWhy,
            size: Small,
            classes: [User, Agent], writes: false, served_by: Runners,
            doc: "a job's wait chain to its root through the graph's waits_for edges: what it waits for, who holds that and until when",
        ),
        method!(
            "runners/uses", RunnersUses(RunnerUsesParams) -> RunnerUses,
            size: Small,
            classes: [User, Agent], writes: false, served_by: Runners,
            doc: "who holds or uses a path, an image, a cache or an artifact now, from the resource graph",
        ),
        method!(
            "runners/switch", RunnersSwitch(SwitchParams) -> Switches,
            size: Small,
            classes: [User, Agent], writes: false, served_by: Runners,
            doc: "this machine's switches: battery_ok (jobs may start on battery, flagged), the laptop-only mode for a while (heavy jobs may run here, ends by itself) a ceiling on one job's memory and jobs (false: this machine takes no job, every one goes to a runner); a set is the user's, or an agent's session that the matrix row runner.switch lets through (never by default), and with no field it only reads them",
        ),
        method!(
            "runners/audit", RunnersAudit(AuditParams) -> Audit,
            size: Paged { default: AUDIT_DEFAULT_LIMIT, max: AUDIT_MAX_LIMIT },
            classes: [User], writes: false, served_by: Runners,
            doc: "the keys sent to jobs (key_sent) and their reads as runners report them (key_use): names, jobs, attempts, runners, times",
        ),
    ]
}

#[cfg(test)]
mod telemetry_tests {
    use super::*;

    fn range(level: &str, from: u64, to: u64) -> TelemetryRange {
        TelemetryRange {
            runner: serde_json::from_value(serde_json::json!("r1")).unwrap(),
            level: level.into(),
            ids: vec![],
            from,
            to,
            step_ms: 0,
            limit: None,
            cursor: None,
        }
    }

    /// [D] pure: a range asks for a level that exists, a span that runs forward and is at most 366 days.
    #[test]
    fn a_telemetry_range_is_checked() {
        assert!(check_telemetry_range(&range("job", 1, 2)).is_ok());
        assert!(check_telemetry_range(&range("disk", 1, 2)).is_err());
        assert!(check_telemetry_range(&range("job", 2, 2)).is_err());
        assert!(check_telemetry_range(&range("job", 0, TELEMETRY_SPAN_MS)).is_ok());
        assert!(check_telemetry_range(&range("job", 0, TELEMETRY_SPAN_MS + 1)).is_err());
    }

    /// [D] pure: a subscription asks for a level that exists and a rate within an hour.
    #[test]
    fn a_telemetry_subscription_is_checked() {
        let sub = |level: &str, every_ms: u64| TelemetrySubscribe {
            runner: serde_json::from_value(serde_json::json!("r1")).unwrap(),
            level: level.into(),
            ids: vec![],
            every_ms,
        };
        assert!(check_telemetry_subscribe(&sub("slot", 5)).is_ok());
        assert!(check_telemetry_subscribe(&sub("slot", 0)).is_ok());
        assert!(check_telemetry_subscribe(&sub("nope", 5)).is_err());
        assert!(check_telemetry_subscribe(&sub("slot", 3_600_001)).is_err());
    }

    fn history(points: &[u64], series: usize, markers: &[u64]) -> TelemetryHistory {
        TelemetryHistory {
            series: (0..series)
                .map(|s| TelemetrySeries {
                    level: "job".into(),
                    id: format!("j{s}"),
                    metric: "mem_mib".into(),
                    points: points
                        .iter()
                        .map(|&t| TelemetryPoint {
                            t,
                            min: 1.0,
                            max: 2.0,
                            mean: 1.5,
                            last: 2.0,
                        })
                        .collect(),
                })
                .collect(),
            markers: markers
                .iter()
                .map(|&at_ms| TelemetryMarker {
                    at_ms,
                    id: "j0".into(),
                    kind: "admitted".into(),
                    detail: String::new(),
                })
                .collect(),
            next: None,
        }
    }

    /// Cut WHOLE at each `next` until none is left; the windows, each checked on the way.
    fn windows(
        whole: &TelemetryHistory,
        max_points: usize,
        budget: usize,
    ) -> Vec<TelemetryHistory> {
        let mut out = Vec::new();
        let mut from = 0u64;
        loop {
            let rest = TelemetryHistory {
                series: whole
                    .series
                    .iter()
                    .map(|s| TelemetrySeries {
                        points: s.points.iter().filter(|p| p.t >= from).cloned().collect(),
                        ..s.clone()
                    })
                    .collect(),
                markers: whole
                    .markers
                    .iter()
                    .filter(|m| m.at_ms >= from)
                    .cloned()
                    .collect(),
                next: None,
            };
            let (w, next) = rest.cut_window(max_points, budget);
            assert!(w.series.iter().all(|s| s.points.len() <= max_points));
            assert!(w.markers.len() <= TELEMETRY_MARKERS_MAX);
            let first = w.series.iter().flat_map(|s| s.points.first()).count()
                + w.markers.first().iter().count();
            assert!(
                first > 0,
                "a window is never empty while the history is not"
            );
            out.push(w);
            match next {
                Some(t) => {
                    assert!(t > from || from == 0, "the next window starts later");
                    from = t;
                }
                None => return out,
            }
        }
    }

    /// [D] pure: a window that would pass the points a series may hold is cut with the start of the next one, and following
    /// the starts gives every point and every marker once.
    #[test]
    fn a_window_over_the_point_cap_is_cut_with_the_start_of_the_next() {
        let times: Vec<u64> = (1..=10_000).collect();
        let whole = history(&times, 2, &[5, 4097, 9000]);
        let ws = windows(&whole, TELEMETRY_POINTS_MAX, usize::MAX);
        assert_eq!(
            ws.len(),
            3,
            "10,000 points are three windows of at most 4096"
        );
        let (first, next) = whole.clone().cut_window(TELEMETRY_POINTS_MAX, usize::MAX);
        assert_eq!(first.series[0].points.len(), TELEMETRY_POINTS_MAX);
        assert_eq!(next, Some(4097), "the first instant left out");
        assert_eq!(first.markers.len(), 1, "only the marker inside the window");
        let points: usize = ws.iter().map(|w| w.series[0].points.len()).sum();
        let markers: usize = ws.iter().map(|w| w.markers.len()).sum();
        assert_eq!((points, markers), (10_000, 3));
    }

    /// [D] pure: a history inside every bound is one window and has no next.
    #[test]
    fn a_window_inside_the_bounds_has_no_next() {
        let whole = history(&[1, 2, 3], 2, &[2]);
        let (w, next) = whole.clone().cut_window(TELEMETRY_POINTS_MAX, usize::MAX);
        assert_eq!((w, next), (whole, None));
    }

    /// [D] pure: the byte budget cuts a window too (many series, few points each), and one instant over the budget is a
    /// window of its own.
    #[test]
    fn the_byte_budget_cuts_a_window_and_one_instant_is_never_split() {
        let whole = history(&(1..=100).collect::<Vec<u64>>(), 50, &[]);
        let budget = 5_000;
        let ws = windows(&whole, TELEMETRY_POINTS_MAX, budget);
        assert!(ws.len() > 10, "{} windows", ws.len());
        for w in &ws {
            // the budget counts the points and markers; a series' name is the same in every window
            let bytes: usize = w
                .series
                .iter()
                .flat_map(|s| s.points.iter())
                .map(|p| serde_json::to_string(p).unwrap().len())
                .sum();
            let instants: std::collections::BTreeSet<u64> = w
                .series
                .iter()
                .flat_map(|s| s.points.iter().map(|p| p.t))
                .collect();
            assert!(
                bytes <= budget || instants.len() == 1,
                "a window of {} instants holds {bytes} bytes",
                instants.len()
            );
        }
        let points: usize = ws
            .iter()
            .flat_map(|w| w.series.iter())
            .map(|s| s.points.len())
            .sum();
        assert_eq!(points, 5_000);
        // one instant of 50 series is over a budget of 100 bytes: still a window, never an empty one
        let (w, next) = whole.cut_window(TELEMETRY_POINTS_MAX, 100);
        assert_eq!(w.series.iter().map(|s| s.points.len()).sum::<usize>(), 50);
        assert_eq!(next, Some(2));
    }

    /// [D] pure: the constants say what the schema says.
    #[test]
    fn the_window_bounds_are_the_schemas_caps() {
        let schema = schemars::schema_for!(TelemetryHistory);
        let v = serde_json::to_value(&schema).unwrap();
        assert_eq!(
            v["properties"]["markers"]["maxItems"],
            TELEMETRY_MARKERS_MAX
        );
        let series = &v["$defs"]["TelemetrySeries"]["properties"]["points"];
        assert_eq!(series["maxItems"], TELEMETRY_POINTS_MAX);
    }

    /// [D] pure (Task 23): the IO limit of `runners/add` and `runners/set` is a percent, 1 to 100, or absent
    #[test]
    fn an_io_limit_is_a_percent() {
        let add = |io: Option<u64>| {
            let mut v = serde_json::json!({"host": "desktop", "trust": "mine"});
            if let Some(n) = io {
                v["io_pct"] = serde_json::json!(n);
            }
            serde_json::from_value::<AddParams>(v).unwrap()
        };
        let set = |io: Option<u64>| {
            let mut v = serde_json::json!({"name": "desktop"});
            if let Some(n) = io {
                v["io_pct"] = serde_json::json!(n);
            }
            serde_json::from_value::<SetParams>(v).unwrap()
        };
        for ok in [None, Some(1), Some(35), Some(100)] {
            assert!(check_add(&add(ok)).is_ok(), "{ok:?}");
            assert!(check_set(&set(ok)).is_ok(), "{ok:?}");
        }
        for bad in [0, 101, 1000] {
            assert!(check_add(&add(Some(bad))).is_err(), "{bad}");
            assert!(check_set(&set(Some(bad))).is_err(), "{bad}");
        }
    }

    /// [D] a runner's state on the wire is one tagged object (`kind`), with its data in named fields, and the list's words
    /// are made from it: a client never parses the words, a bench says its reason and strike times as fields.
    #[test]
    fn a_runner_state_is_a_tagged_object_and_the_words_come_from_it() {
        let benched = RunnerStatus::Benched {
            reason: "infra: setup".into(),
            strikes_at: vec![0, 7200],
        };
        assert_eq!(
            serde_json::to_value(&benched).unwrap(),
            serde_json::json!({"kind": "benched", "reason": "infra: setup", "strikes_at": [0, 7200]})
        );
        assert_eq!(benched.text(), "benched: infra: setup (00:00, 02:00)");
        assert_eq!(
            serde_json::to_value(RunnerStatus::NeedsLogin {
                command: "ssh r1 true".into()
            })
            .unwrap(),
            serde_json::json!({"kind": "needs-login", "command": "ssh r1 true"})
        );
        for s in [
            RunnerStatus::NotConnected,
            RunnerStatus::Ready,
            RunnerStatus::Unproven { failed: None },
            RunnerStatus::Unproven {
                failed: Some("no canary".into()),
            },
            RunnerStatus::OldProtocol { theirs: 3, ours: 4 },
            benched,
            RunnerStatus::NeedsKeys,
            RunnerStatus::AwaitingConfirm,
            RunnerStatus::Unreachable,
            RunnerStatus::Sleeping,
            RunnerStatus::Draining,
            RunnerStatus::DrainingForUpgrade,
            RunnerStatus::Preempting,
            RunnerStatus::Copying {
                detail: "copying the bundle (1 of 3)".into(),
            },
        ] {
            let back: RunnerStatus =
                serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
            assert_eq!(back, s);
            assert!(!s.text().is_empty());
        }
        assert!(RunnerStatus::Ready.is_ready());
        assert!(!RunnerStatus::Sleeping.is_ready());
    }

    /// [D] pure: a pin of `runners/add` and `runners/probe-host` is a SHA-256 fingerprint, `SHA256:` and 43 base64
    /// characters, at most 16 of them
    #[test]
    fn a_pin_is_a_sha256_fingerprint() {
        let good = format!("SHA256:{}", "aB3/+".repeat(8) + "xyz");
        assert_eq!(good.len(), 7 + 43);
        let add = |pins: Vec<String>| {
            serde_json::from_value::<AddParams>(
                serde_json::json!({"host": "desktop", "trust": "mine", "pin": pins}),
            )
            .unwrap()
        };
        let probe = |pins: Vec<String>| {
            serde_json::from_value::<ProbeParams>(
                serde_json::json!({"host": "desktop", "pin": pins}),
            )
            .unwrap()
        };
        assert!(check_add(&add(vec![good.clone()])).is_ok());
        assert!(check_probe_host(&probe(vec![good.clone()])).is_ok());
        assert!(check_add(&add(vec![])).is_ok());
        for bad in [
            String::new(),
            "SHA256:".into(),
            "SHA256:short".into(),
            "MD5:aa:bb:cc".into(),
            format!("{good}x"),
            good.replace("SHA256:", "sha256:"),
            format!("SHA256:{}", "!".repeat(43)),
        ] {
            let e = check_add(&add(vec![bad.clone()])).unwrap_err();
            assert!(format!("{e:?}").contains("pin"), "{bad:?}: {e:?}");
            assert!(
                check_probe_host(&probe(vec![bad.clone()])).is_err(),
                "{bad:?}"
            );
        }
        assert!(check_add(&add(vec![good.clone(); 17])).is_err());
    }
}
