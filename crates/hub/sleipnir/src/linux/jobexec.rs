//! job-exec: the process a job's unit runs (`sleipnir job-exec <dir>`). It runs the job's command inside its own
//! service, so the podman client and conmon land there too, at its OOM score (900) and in the job's slice; the
//! containers sit beside it at 1000. It watches the job slice's `memory.events`; when the kernel kills anything of
//! the job for memory it writes `oom`, then stops the whole job slice, since one container's OOM is the job's. At the
//! end it writes `result.json`, whatever happened, unless it was killed itself.
//!
//! The attempt's folder holds `job.json` (the [`JobExec`] spec), the attempt's log, `offsets.json` (where each state
//! dir's `check.log` stood at the start, so only this attempt's part is read), a `kill_reason` when the scheduler
//! killed the job (written before the kill; `evicted` for an eviction), `disturbed` when the scheduler paused or
//! evicted it (its red is then `Suspect`), and `result.json`.

use crate::jobs::parse::{self, Parser};
use crate::jobs::phases;
use crate::jobs::result::{DiskEnd, ResultJson, RowResult};
use forseti::classify::{ExitEvidence, infra};
use forseti::phase_row::name;
use forseti::{Expect, Grant, Verdict};
use jord::linux::jobwait;
use jord::linux::podman::{self, DEADLINE_ENV};
use jord::linux::probe::CgroupStat;
use jord::linux::progress::{self, GuardLimits, Tracker};
use jord::linux::psi;
use jord::linux::{run, slices};
use serde::{Deserialize, Serialize};
use std::io::{self, Read};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

mod relay;

/// The spec's file name in the attempt's folder.
pub const SPEC: &str = "job.json";
/// The attempt's record, which `serve` writes.
pub const META: &str = "attempt.json";
/// The kill reason's file name.
pub const KILL_REASON: &str = "kill_reason";
/// The state logs' start offsets.
pub const OFFSETS: &str = "offsets.json";
/// The kill reason the scheduler writes for an eviction.
pub const EVICTED: &str = "evicted";

/// The file job-exec writes, at each guard reading in which the job used CPU above the guard's floor: the time, in
/// milliseconds since the epoch. `serve` sends the hub an `active` frame when it changes.
pub const ACTIVE: &str = "active";
/// The most of the attempt's log the parser reads (the live log's cap).
pub const LOG_CAP: u64 = 64 << 20;

/// What job-exec runs, and how it judges it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobExec {
    pub id: String,
    pub attempt: u32,
    /// The machine's name in the result.
    pub machine: String,
    /// The job's slice: stopped whole on an OOM or the timeout.
    pub slice: String,
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: Option<PathBuf>,
    /// The attempt's log (the unit appends the command's output to it).
    pub log: PathBuf,
    /// The `check.log` files of the job's state dirs.
    pub state_logs: Vec<PathBuf>,
    /// The attempt's writable layer over its tree ([`jord::linux::overlay`]): removed once the job is judged.
    #[serde(default)]
    pub overlay: Option<jord::linux::overlay::Overlay>,
    /// The preset's report, where the stage writes it: the parser reads it, not the log, and a report the stage did
    /// not write is a red that names it.
    #[serde(default)]
    pub report: Option<jord::linux::overlay::ReportFile>,
    /// The job gets keys: refused unless its service can't swap.
    pub keyed: bool,
    pub parser: Parser,
    pub expect: Expect,
    pub grant: Grant,
    pub timeout_s: u64,
    /// The progress guard's stall and silent limits in seconds (`linux::progress`); none: the defaults.
    #[serde(default)]
    pub stall_s: Option<u64>,
    #[serde(default)]
    pub silent_s: Option<u64>,
    /// The CPU time the job may use, in CPU seconds, from its history (`forseti::history::cpu_limit_s`); none: no such
    /// limit (too few cold runs, or a host that does not read CPU time).
    #[serde(default)]
    pub cpu_s: Option<u64>,
    /// How many runs of its history `cpu_s` came from, for a stop's words (0: not known).
    #[serde(default)]
    pub cpu_runs: u32,
    /// The preset's `unit-from-argv` pattern: how the peaks name a process's unit (none: its first path argument).
    #[serde(default)]
    pub unit_from_argv: Option<String>,
    /// The job's helper (keys, network, the disk watch), started before the command; none: the job has no helper.
    #[serde(default)]
    pub helper: Option<HelperSpec>,
    /// The file the job's cache stats command writes (it runs after the job, inside its container: argv carries it), and
    /// the reader of its text: job-exec reads it once the job has ended ([`crate::jobs::cachestats`]).
    #[serde(default)]
    pub cache_stats: Option<crate::jobs::cachestats::StatsFile>,
    /// Why the job is not recorded (recorded keys): its slot does not hold the tree the hub keyed. The recorder reads it.
    #[serde(default)]
    pub no_trace: Option<forseti::recorded::NoTraceReason>,
    /// The container is made before the command and its layers are the runner's own mounts
    /// ([`jord::linux::ownmount`]): job-exec runs the create, mounts them with the container's label, then runs `argv`
    /// (which starts it), and unmounts them when the command has ended. None: `argv` runs the container itself.
    #[serde(default)]
    pub own: Option<OwnStart>,
    /// A debug job: the command's stdin and stdout are the debug stream ([`relay`]), and the progress guard is off
    /// (a job that waits at a breakpoint uses no CPU and writes nothing).
    #[serde(default)]
    pub debug: bool,
}

/// A container that starts after the runner's own mounts of its layers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OwnStart {
    /// `podman create ...`, after `podman`.
    pub create: Vec<String>,
    pub mounts: Vec<jord::linux::ownmount::OwnMount>,
}

/// How the container named CONTAINER of REQ (under CAPS, placed by RA) starts: the command line (`podman run …`), or, with
/// layers of the runner's own, `podman start -a CONTAINER` and what comes before it ([`JobExec::own`]).
pub fn container_start(
    req: &podman::ContainerReq,
    caps: &podman::Caps,
    ra: &podman::RunnerArgs,
    container: &str,
) -> villa::Result<(Vec<String>, Option<OwnStart>)> {
    let mut args = vec![];
    let (words, mounts) = podman::built(req, caps, ra).map_err(podman::Refusal::into_error)?;
    for a in words {
        args.push(
            a.into_string()
                .map_err(|_| villa::Error::invalid("a podman argument is not UTF-8"))?,
        );
    }
    let mut argv = vec!["podman".to_string()];
    if mounts.is_empty() {
        argv.append(&mut args);
        return Ok((argv, None));
    }
    argv.extend(["start".into(), "-a".into(), container.into()]);
    Ok((
        argv,
        Some(OwnStart {
            create: args,
            mounts,
        }),
    ))
}

/// Makes the command line of [`container_start`] keep its stdin open (`-i`), for a debug job: `run` and `create` take it,
/// and `start -a` of a container with layers of the runner's own too.
pub fn interactive(argv: &mut Vec<String>, own: Option<&mut OwnStart>) {
    let after = |words: &mut Vec<String>, word: &str| {
        if let Some(i) = words.iter().position(|w| w == word) {
            words.insert(i + 1, "-i".into());
        }
    };
    match own {
        None => after(argv, "run"),
        Some(o) => {
            after(&mut o.create, "create");
            after(argv, "-a");
        }
    }
}

/// What the job helper serves the job: `sleipnir job-helper` in the job's own service, ended with job-exec.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HelperSpec {
    /// The runner folder: its disk is watched (empty: no watch).
    #[serde(default)]
    pub root: PathBuf,
    /// The keys the job may read (names only).
    #[serde(default)]
    pub keys: Vec<String>,
    /// The hub's allow-list file: the job has network through the helper's proxy.
    #[serde(default)]
    pub hub_allow: Option<PathBuf>,
    /// A networked job's relay sidecar (its container name), which the helper starts before the job.
    #[serde(default)]
    pub net: Option<jord::linux::podman::JobNet>,
    /// The sidecar's `podman` arguments (`linux::podman::sidecar_argv`).
    #[serde(default)]
    pub sidecar_argv: Vec<String>,
    /// The job's container, killed when the disk watch stops the job.
    #[serde(default)]
    pub container: Option<String>,
    /// A Mac job's proxy (`darwin::proxy`): the listeners job-exec inherits under these numbers (on `127.0.0.1`, and
    /// on `::1` unless the Mac has no IPv6 loopback), and its loopback port. Linux's helper has none.
    #[serde(default)]
    pub proxy_fd: Option<i32>,
    #[serde(default)]
    pub proxy_v6_fd: Option<i32>,
    #[serde(default)]
    pub proxy_port: Option<u16>,
    /// A traced stage's recording (recorded keys): the helper listens for the shim and sends the result at its end.
    #[serde(default)]
    pub record: Option<RecordSpec>,
}

/// What the helper needs to record a traced stage (docs/develop/sleipnir.md, "The recorder").
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecordSpec {
    /// The attempt's nonce: the shim sends it back, so only this attempt's container is taken.
    pub nonce: u64,
    /// Why the stage is not traced (no access, network or keys, a listing that differs): the helper then records nothing
    /// and says so.
    #[serde(default)]
    pub untraced: Option<forseti::recorded::NoTraceReason>,
    /// The job's mounts with their classes.
    pub mounts: njosn::MountTable,
    /// The stage's facts and tables (the preset's).
    pub trace: forseti::recorded::TraceSpec,
    /// Where the stage's script writes its tables, on the host (none: the stage has no output to write them in).
    #[serde(default)]
    pub tables_dir: Option<PathBuf>,
    /// Container path prefix to host path prefix, for the files the tables name (a dep file).
    #[serde(default)]
    pub maps: Vec<(PathBuf, PathBuf)>,
    /// For an output folder that is the lower layer of the job's own layer: its container path prefix and the lower
    /// folder on the host. A file that the job did not write (a unit that cargo found fresh) is there, not in `maps`'
    /// upper folder.
    #[serde(default)]
    pub lowers: Vec<(PathBuf, PathBuf)>,
}

/// The record of key requests that got no key in time (the helper writes it before `drgnx-key` exits 75).
pub const KEY_TIMEOUT: &str = "key-timeout";
/// The socket `serve` hands keys over, in the attempt's folder.
pub const HELPER_SOCK: &str = "helper.sock";
/// The record of delivered reads (`{"name":…,"at":…}` per line).
pub const KEY_USE: &str = "key-use";

impl JobExec {
    /// Writes the spec into the attempt's folder DIR.
    pub fn write(&self, b: &saman::Blocking, dir: &Path) -> io::Result<()> {
        write_atomic(
            b,
            dir,
            SPEC,
            &serde_json::to_vec_pretty(self).map_err(io::Error::other)?,
        )
    }

    /// Reads DIR's spec.
    pub fn read(b: &saman::Blocking, dir: &Path) -> io::Result<JobExec> {
        serde_json::from_slice(&eitri::fs::read(b, dir.join(SPEC))?).map_err(io::Error::other)
    }
}

fn write_atomic(b: &saman::Blocking, dir: &Path, name: &str, body: &[u8]) -> io::Result<()> {
    Ok(eitri::replace_file(
        b,
        std::path::Path::new(&dir.join(name)),
        body,
    )?)
}

/// Records REASON (`infra: disk`, `evicted`, …) in DIR before the scheduler kills the job, so the verdict names it.
pub fn kill_reason(b: &saman::Blocking, dir: &Path, reason: &str) -> io::Result<()> {
    write_atomic(b, dir, KILL_REASON, reason.as_bytes())
}

/// The record of what the runner's controller did to the attempt (the allocator design, 5.3.5), in its folder: the one
/// store of the attempt's slow and freeze state. `serve` is its one writer, and writes it after the act took (a slow, a
/// freeze, a thaw: act, check, then record; an act that failed writes nothing); a `serve` that starts again reads it
/// back, and job-exec reads the frozen time from it. A `serve` killed between a freeze and its record finds the job by
/// its `disturbed` mark (`paused`) at its start and lets it go.
pub const CONTROL: &str = "control";

/// The controller's record of one attempt ([`CONTROL`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Control {
    /// How many times the controller froze it: the cooldown after the next thaw doubles with each.
    pub freezes: u32,
    /// How many times the controller acted on it (slowed or froze it): a job acted on before goes later in the rank.
    pub acted: u32,
    /// Its `memory.high` is held at its use and its CPU weight at 1.
    pub slowed: bool,
    /// Frozen since this time (the wall clock, ms); none: not frozen now.
    pub frozen_since_ms: Option<u64>,
    /// The time of its freezes that ended, ms.
    pub frozen_ms: u64,
    /// The pressure the freeze was for, and its value then (percent): what the hub is told again after a restart.
    pub signal: Option<forseti::control::Signal>,
    pub pct: u32,
    /// The job's need at the freeze, MiB.
    pub need_mib: u64,
    /// A freeze for the disk: the job's disk work then, MB/s; none: another freeze, or it was not measured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_mbs: Option<u64>,
    /// The controller killed it (a shed or the one-job kill): it is never acted on again while it ends.
    pub killed: bool,
    /// No new freeze of it before this time (the wall clock, ms; 0: none): its cooldown after a thaw or a refused
    /// freeze, kept here so a restart of `serve` keeps it.
    pub cool_until_ms: u64,
    /// The user's `jobs pause` holds it, and who paused it: only the hub's `thaw` lets it go. This record is the pause's
    /// one store (a restart reads it here), written only after the pause took.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by_user: Option<String>,
    /// Paused by the user since this time (the wall clock, ms); its time joins `frozen_ms` at the resume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_since_ms: Option<u64>,
    /// The priority that the hub gave it during its run (the highest of the jobs that wait for it), once its weights
    /// follow it; none: the priority of its offer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prio: Option<forseti::Priority>,
}

impl Control {
    /// The attempt is held now, by the controller's freeze or by the user's pause: its processes stand still.
    pub fn held(&self) -> bool {
        self.frozen_since_ms.is_some() || self.by_user.is_some()
    }

    /// BY paused it at NOW_MS (the user's `jobs pause`).
    pub fn paused(&mut self, by: String, now_ms: u64) {
        self.by_user = Some(by);
        self.paused_since_ms = Some(now_ms);
    }

    /// The user's pause ended at NOW_MS: its time is frozen time from here on.
    pub fn resumed(&mut self, now_ms: u64) {
        self.by_user = None;
        if let Some(since) = self.paused_since_ms.take() {
            self.frozen_ms += now_ms.saturating_sub(since);
        }
    }

    /// The record in DIR; an attempt with none (or one that does not read) has had nothing done to it.
    pub fn read(b: &saman::Blocking, dir: &Path) -> Control {
        eitri::fs::read_to_string(b, dir.join(CONTROL))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    /// Writes the record in DIR (atomically: job-exec reads it while the job runs).
    pub fn write(&self, b: &saman::Blocking, dir: &Path) -> io::Result<()> {
        let text = serde_json::to_string(self).map_err(io::Error::other)?;
        write_atomic(b, dir, CONTROL, text.as_bytes())
    }

    /// All the time it was held at NOW_MS (the wall clock): the freezes and the pauses that ended and the one that stands
    /// (the freezer takes only one at a time).
    pub fn frozen_total_ms(&self, now_ms: u64) -> u64 {
        let since = self.frozen_since_ms.or(self.paused_since_ms);
        self.frozen_ms + since.map_or(0, |s| now_ms.saturating_sub(s))
    }
}

/// The time box of a job with a limit of TIMEOUT_S seconds whose record is CTL, at NOW_MS: frozen time is not run time,
/// so the box grows by all the time it was frozen (the allocator design, 5.3.5). job-exec is the one owner of the job's
/// time: it ends the job at this box. `serve` reads the box only to see that job-exec did not.
pub fn time_box(timeout_s: u64, ctl: &Control, now_ms: u64) -> Duration {
    Duration::from_secs(timeout_s.max(1)) + Duration::from_millis(ctl.frozen_total_ms(now_ms))
}

/// The wall clock, ms since the epoch.
pub fn wall_ms() -> u64 {
    stund::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// The mark the scheduler leaves in the attempt's folder before it pauses or evicts the job.
pub const DISTURBED: &str = "disturbed";

/// Marks the attempt in DIR disturbed (WHY: `paused`, `evicted`): its time is no fair sample, and a red from it is
/// `Suspect`.
pub fn disturbed(b: &saman::Blocking, dir: &Path, why: &str) -> io::Result<()> {
    write_atomic(b, dir, DISTURBED, why.as_bytes())
}

pub(crate) fn read_kill_reason(b: &saman::Blocking, dir: &Path) -> Option<String> {
    eitri::read_string(
        b,
        std::path::Path::new(&dir.join(KILL_REASON)),
        eitri::SMALL_FILE,
    )
    .ok()
    .map(|s| s.trim().to_string())
    .filter(|s| !s.is_empty())
}

/// This process's own cgroup directory (its service), from `/proc/self/cgroup`.
fn own_cgroup(b: &saman::Blocking) -> io::Result<PathBuf> {
    let text = eitri::read_string(
        b,
        std::path::Path::new(&format!("/proc/{}/cgroup", std::process::id())),
        eitri::SMALL_FILE,
    )?;
    let rel = text
        .lines()
        .find_map(|l| l.strip_prefix("0::"))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "no cgroup v2 line in the process's cgroup file",
            )
        })?;
    Ok(Path::new("/sys/fs/cgroup").join(rel.trim_start_matches('/')))
}

/// The disk counters of the job slice at DIR now that its command has ended; AFTER is the look at its other files.
fn disk_end(b: &saman::Blocking, dir: &Path, after: &CgroupStat) -> DiskEnd {
    DiskEnd {
        at_ms: wall_ms(),
        wait_us: psi::total(b, &psi::cgroup(dir, psi::Kind::Io), true),
        read: after.io.read,
        written: after.io.written,
    }
}

/// The job slice's directory: the parent of job-exec's own service, which must be SLICE.
fn job_slice_dir(b: &saman::Blocking, slice: &str) -> Result<PathBuf, String> {
    let own = own_cgroup(b).map_err(|e| format!("job-exec's cgroup: {e}"))?;
    let parent = own.parent().map(Path::to_path_buf).unwrap_or_default();
    if parent.file_name().and_then(|n| n.to_str()) != Some(slice) {
        return Err(format!(
            "job-exec runs in {}, not in its slice {slice}",
            own.display()
        ));
    }
    Ok(parent)
}

fn file_len(b: &saman::Blocking, p: &Path) -> u64 {
    eitri::fs::metadata(b, p).map(|m| m.len()).unwrap_or(0)
}

fn read_log(b: &saman::Blocking, p: &Path) -> Vec<u8> {
    let mut out = vec![];
    if let Ok(f) = eitri::fs::open(b, p) {
        // a log that stops being readable part way is parsed as far as it got
        if let Err(e) = f.take(LOG_CAP).read_to_end(&mut out) {
            tracing::debug!(error = %e, "the job's log ended early");
        }
    }
    out
}

/// The xattrs `systemd-oomd` sets on a cgroup it kills (its `oomd-util.c`): `user.oomd_ooms` counts the kills of that
/// cgroup, `user.oomd_kill` the processes killed.
const OOMD_XATTRS: [&str; 2] = ["user.oomd_ooms", "user.oomd_kill"];
/// How deep under the job's slice [`oomd_marked`] looks (the slice, its service, the containers' scopes, theirs).
const OOMD_DEPTH: u32 = 6;

/// The number NAME holds on PATH (an xattr of ASCII digits); 0 when it is not set or cannot be read.
fn xattr_count(_b: &saman::Blocking, path: &Path, name: &str) -> u64 {
    let mut buf = [0u8; 32];
    rustix::fs::getxattr(path, name, &mut buf)
        .ok()
        .and_then(|n| std::str::from_utf8(&buf[..n.min(buf.len())]).ok())
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

/// Whether DIR (the job's cgroup) or a cgroup under it, down to DEPTH levels, holds one of oomd's xattrs as READ says
/// ([`xattr_count`]): oomd marks the cgroup it kills, and a kill that no limit counted and no line says is oomd's by
/// this mark. One look after the kill: no timer, no journal.
fn oomd_marked(
    b: &saman::Blocking,
    dir: &Path,
    depth: u32,
    read: &dyn Fn(&Path, &str) -> u64,
) -> bool {
    if OOMD_XATTRS.iter().any(|n| read(dir, n) > 0) {
        return true;
    }
    depth > 0
        && eitri::fs::read_dir(b, dir).is_ok_and(|rd| {
            rd.flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .any(|e| oomd_marked(b, &e.path(), depth - 1, read))
        })
}

/// How long `podman events` may take to say what it has.
const EVENTS_LIMIT: Duration = Duration::from_secs(10);

/// Whether PODMAN's `kill` events for container NAME, as `--format '{{.Status}} {{.Name}}'` prints them, hold one:
/// somebody ran `podman kill` (or its API) on the container. The event does not say which process; the reason says what
/// is known.
fn kill_event(events: &str, name: &str) -> Option<String> {
    events
        .lines()
        .any(|l| l.split_whitespace().next() == Some("kill"))
        .then(|| format!("podman kill of {name}"))
}

/// Who killed the job's container NAME while it ran (for the last SINCE of it), from PROGRAM's (`podman`) own events:
/// none when there is no container, no `kill` event, or the events could not be read.
fn who_killed(
    b: &saman::Blocking,
    program: &Path,
    container: Option<&str>,
    since: Duration,
) -> Option<String> {
    let name = container?;
    let since = format!("{}s", since.as_secs() + 5);
    let out = match run::limited(
        b,
        program,
        &[
            "events",
            "--stream=false",
            "--since",
            &since,
            "--filter",
            &format!("container={name}"),
            "--filter",
            "event=kill",
            "--format",
            "{{.Status}} {{.Name}}",
        ],
        &[],
        EVENTS_LIMIT,
    ) {
        Ok(o) if o.status.success() => o,
        Ok(o) => {
            annall::eline!(
                "sleipnir job-exec: podman events: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            );
            return None;
        }
        Err(e) => {
            annall::eline!("sleipnir job-exec: podman events: {e}");
            return None;
        }
    };
    kill_event(&String::from_utf8_lossy(&out.stdout), name)
}

/// What the run saw, for the verdict.
#[derive(Default)]
struct Seen {
    /// Who sent the SIGKILL that ended the command, when none of ours did ([`who_killed`]).
    killer: Option<String>,
    /// systemd-oomd's xattrs were on the job's cgroup after a SIGKILL ([`oomd_marked`]).
    oomd_marked: bool,
    /// A traced job's helper ended without its recording.
    recorder_gone: bool,
    /// The job slice's own `memory.events` `oom` grew: the job hit its own limit.
    oom: bool,
    /// The job slice's `oom_kill` (or `oom_group_kill`) grew: the kernel's OOM killer ended processes of the job.
    oom_kill: bool,
    /// The work slice's `oom` grew: a crowd of jobs hit the work slice's limit.
    work_oom: bool,
    timed_out: bool,
    /// A kill reason appeared while the command ran (the scheduler, the disk watch): the job is stopped whole.
    stopped: bool,
    signal: Option<i32>,
    exit_code: Option<i32>,
    setup: Option<String>,
    /// The most of the job's non-reclaimable memory, with what is in swap ([`CgroupStat::need_with_swap_bytes`]), that any look at its slice found, bytes. The
    /// one source of the row's peak: no cgroup file holds the peak of memory without the page cache (`memory.peak` counts
    /// it, and a build's written files make it many GiB).
    mem_peak: u64,
}

/// The job helper, running: dropping its stdin ends it.
struct Helper {
    child: draugr::StdChild,
    stdout: Option<io::BufReader<std::process::ChildStdout>>,
}

impl Helper {
    /// Starts `sleipnir job-helper` for DIR and waits for its `ready` line.
    fn start(b: &saman::Blocking, dir: &Path, h: &HelperSpec) -> Result<Helper, String> {
        let exe = std::env::current_exe().map_err(|e| format!("this binary's path: {e}"))?;
        let log = eitri::open_append(
            b,
            std::path::Path::new(&dir.join("helper.log")),
            Some(0o644),
        )
        .map_err(|e| format!("the helper's log: {e}"))?;
        let mut args: Vec<std::ffi::OsString> =
            vec!["job-helper".into(), "--dir".into(), dir.into()];
        if let Some(f) = &h.hub_allow {
            args.push("--hub-allow".into());
            args.push(f.into());
        }
        let spec = draugr::Spec {
            program: exe,
            args,
            env: jord::tool::tool_env(b, &[]),
            cwd: None,
            stdin_null: false,
            pass_fds: vec![],
            new_session: false,
        };
        let opts = draugr::Opts {
            stdout: draugr::Redirect::Pipe,
            stderr: draugr::Redirect::To(std::sync::Arc::new(std::os::fd::OwnedFd::from(log))),
            ..draugr::Opts::default()
        };
        let mut child =
            draugr::spawn_direct(b, &spec, &opts).map_err(|e| format!("the job helper: {e}"))?;
        let mut line = String::new();
        // the pipe stays open: a traced job's recording comes on it at the end
        let mut stdout = child.stdout.take().map(io::BufReader::new);
        let read = stdout
            .as_mut()
            .map(|r| io::BufRead::read_line(r, &mut line));
        if !matches!(read, Some(Ok(_))) || !line.starts_with("ready ") {
            // the helper never came up: it is stopped and reaped, and if that fails there is nothing left to hold
            drop(child.kill());
            drop(child.wait());
            return Err(format!(
                "the job helper didn't start (its log: {})",
                dir.join("helper.log").display()
            ));
        }
        Ok(Helper { child, stdout })
    }

    /// Ends the helper: its stdin closes, it zeroes its keys, sends a traced job's recording and exits. A helper that
    /// had ended before its stdin closed died (killed, crashed): that is told, with whatever it had sent.
    fn end(mut self) -> HelperEnd {
        let early = matches!(self.child.try_wait(), Ok(Some(_)));
        drop(self.child.stdin.take());
        let recorded = self.stdout.take().and_then(recorded_in);
        let clean = match self.child.wait() {
            Ok(st) => st.success(),
            Err(e) => {
                tracing::debug!(error = %e, "waiting for the job helper");
                false
            }
        };
        HelperEnd {
            recorded,
            died: early || !clean,
        }
    }
}

/// What job-exec waits on while the command of process JOB runs; RECORDER, the helper of a traced job, wakes it too when
/// it ends.
fn job_wait(job: u32, recorder: Option<&Helper>) -> io::Result<jobwait::Wait> {
    let mut wait = jobwait::Wait::new(job)?;
    if let Some(h) = recorder {
        wait.watch_also_end(h.child.id())?;
    }
    Ok(wait)
}

/// Whether the helper has ended while the job runs.
fn recorder_ended(helper: Option<&mut Helper>) -> bool {
    helper.is_some_and(|h| matches!(h.child.try_wait(), Ok(Some(_))))
}

/// The recording that a traced job's helper sent (`recorded <json>`): the last one on OUT.
#[cfg(target_os = "linux")]
fn recorded_in(
    out: io::BufReader<std::process::ChildStdout>,
) -> Option<forseti::recorded::Recorded> {
    let mut recorded = None;
    for line in io::BufRead::lines(out).map_while(Result::ok) {
        if let Some(json) = line.strip_prefix(crate::helper::RECORDED)
            && let Ok(r) = serde_json::from_str(json.trim())
        {
            recorded = Some(r);
        }
    }
    recorded
}

/// A system with no job helper has no recording: a job there never starts one.
#[cfg(not(target_os = "linux"))]
fn recorded_in(
    _out: io::BufReader<std::process::ChildStdout>,
) -> Option<forseti::recorded::Recorded> {
    None
}

/// How the helper ended.
struct HelperEnd {
    /// The recording that a traced job's helper sent (`recorded <json>`).
    recorded: Option<forseti::recorded::Recorded>,
    /// It ended before its stdin closed, or with a failure status.
    died: bool,
}

/// An attempt that must not run (WHY: its slot can't be held at its inputs): `infra: setup`, WHY in its log and in a
/// `result.json` of DIR. The process's exit code: 0 when the result is written, else 2.
pub fn setup_failed(b: &saman::Blocking, dir: &Path, why: &str) -> std::process::ExitCode {
    use io::Write;
    use std::process::ExitCode;
    annall::eline!("sleipnir job-exec: {}: {why}", dir.display());
    let Ok(spec) = JobExec::read(b, dir) else {
        return ExitCode::from(2);
    };
    if let Err(e) = eitri::open_append(b, Path::new(&spec.log), Some(0o644))
        .map_err(io::Error::from)
        .and_then(|mut f| writeln!(f, "sleipnir job-exec: the attempt can't start: {why}"))
    {
        annall::eline!("sleipnir job-exec: {}: {e}", spec.log.display());
    }
    let r = ResultJson {
        verdict: Verdict::Infra(infra::SETUP.into()),
        step: None,
        infra: Some(format!("infra: {}", infra::SETUP)),
        counts: Default::default(),
        rows: vec![],
        failing: vec![],
        machine: spec.machine,
        grant: spec.grant,
        wall_s: 0.0,
        cpu_s: 0.0,
        mem_peak_mib: 0,
        peak_with_cache_mib: 0,
        io_mib: 0,
        written_mib: 0,
        disk_end: None,
        mem_overshoot_mib: None,
        peaks: vec![],
        cache: None,
        recorded: None,
        phases: vec![],
        disturbed: false,
        log: spec.log.display().to_string(),
    };
    match r.write(b, dir) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::from(2),
    }
}

/// Runs SPEC from the attempt's folder DIR and writes `result.json` there; the result.
pub fn run(b: &saman::Blocking, dir: &Path, spec: &JobExec) -> ResultJson {
    let t0 = stund::Instant::now();
    let setup_lap = stund::Lap::start();
    let mut rows: Vec<forseti::phase_row::PhaseRow> = vec![];
    let offsets: Vec<(PathBuf, u64)> = spec
        .state_logs
        .iter()
        .map(|p| (p.clone(), file_len(b, p)))
        .collect();
    if let Err(e) = write_atomic(
        b,
        dir,
        OFFSETS,
        &serde_json::to_vec(&offsets).unwrap_or_default(),
    ) {
        annall::eline!("sleipnir job-exec: the log offsets: {e}");
    }
    let mut seen = Seen::default();
    let slice = job_slice_dir(b, &spec.slice);
    let before = slice
        .as_ref()
        .ok()
        .and_then(|d| CgroupStat::read(b, d).ok())
        .unwrap_or_default();
    // the work slice (the job slice's parent) holds the crowd's stop: its `oom` counts what the job slice's own does not
    let work_dir = slice
        .as_ref()
        .ok()
        .and_then(|d| d.parent())
        .map(Path::to_path_buf);
    let work_before = work_dir
        .as_deref()
        .and_then(|d| CgroupStat::read(b, d).ok())
        .unwrap_or_default();
    let killed =
        |s: &CgroupStat| s.oom_kill > before.oom_kill || s.oom_group_kill > before.oom_group_kill;
    match (&slice, spec.keyed) {
        (Err(e), _) => seen.setup = Some(e.clone()),
        (Ok(_), true) => {
            // a keyed job's secrets must never reach swap: its service is capped at no swap before the first key
            let swap = own_cgroup(b).and_then(|c| {
                Ok(eitri::read_string(
                    b,
                    std::path::Path::new(&c.join("memory.swap.max")),
                    eitri::SMALL_FILE,
                )?)
            });
            match swap.as_deref().map(str::trim) {
                Ok("0") => {}
                Ok(v) => {
                    seen.setup = Some(format!(
                        "memory.swap.max is {v}, not 0: a keyed job never runs where it can swap"
                    ))
                }
                Err(e) => {
                    seen.setup = Some(format!(
                        "memory.swap.max can't be read ({e}): a keyed job never runs where it can swap"
                    ))
                }
            }
        }
        _ => {}
    }
    if spec.argv.is_empty() {
        seen.setup = Some("the job has no command".into());
    }
    // the helper comes up after the swap check, so no key reaches a service that could swap, and before the command,
    // so its sockets are there to mount
    let mut helper = match (&seen.setup, &spec.helper) {
        (None, Some(h)) => match Helper::start(b, dir, h) {
            Ok(h) => Some(h),
            Err(e) => {
                seen.setup = Some(e);
                None
            }
        },
        _ => None,
    };
    // the progress guard over the job's slice and logs, read every `period_s`
    let limits = guard_limits(spec);
    let period = progress::period_s(&limits);
    let logs: Vec<PathBuf> = std::iter::once(spec.log.clone())
        .chain(spec.state_logs.iter().cloned())
        .collect();
    let slice_dir = slice.as_ref().ok().map(PathBuf::as_path);
    let mut tracker = Tracker::new(progress::read(
        b,
        Duration::ZERO,
        slice_dir,
        &logs,
        &progress::Reading::default(),
    ));
    let mut last = progress::Reading::default();
    // the biggest processes of the job by command and unit, sampled while it runs
    let peaks = if seen.setup.is_none() {
        start_peaks(slice_dir, spec.unit_from_argv.as_deref())
    } else {
        None
    };
    let period = Duration::from_secs(period);
    let mut next = period;
    // the frozen time of the last thaw the guard was started again for
    let mut thawed_ms = Control::read(b, dir).frozen_ms;
    // the setup ends here: the command starts (or never will)
    rows.push(phases::row(name::SETUP, &setup_lap));
    let command_lap = stund::Lap::start();
    let commanded = seen.setup.is_none();
    if seen.setup.is_none() {
        let deadline = stund::wall()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
            + spec.timeout_s;
        let deadline = deadline.to_string();
        let env: Vec<(&str, &str)> = spec
            .env
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .chain([(DEADLINE_ENV, deadline.as_str())])
            .collect();
        let job = draugr::Spec {
            program: (&spec.argv[0]).into(),
            args: spec.argv[1..].iter().map(Into::into).collect(),
            env: jord::tool::tool_env(b, &env),
            cwd: spec.cwd.clone(),
            stdin_null: !spec.debug,
            pass_fds: vec![],
            new_session: false,
        };
        // the unit's stdout and stderr are the attempt's log: the job writes to them as they are. A debug job's stdout is
        // the stream's
        let opts = draugr::Opts {
            stdout: if spec.debug {
                draugr::Redirect::Pipe
            } else {
                draugr::Redirect::Inherit
            },
            stderr: draugr::Redirect::Inherit,
            ..draugr::Opts::default()
        };
        // a container with layers of the runner's own is made and its layers mounted first; the command starts it
        let made = match &spec.own {
            Some(o) => jord::linux::ownmount::create_and_mount(b, &o.create, &env, &o.mounts)
                .map(|_| ())
                .map_err(|e| format!("the container's own mounts: {e}")),
            None => Ok(()),
        };
        // `serve` listens before it starts the job: a stream that cannot be joined starts no command
        let socket = match spec.debug {
            true => relay::connect(b, dir)
                .map(Some)
                .map_err(|e| format!("the debug stream: {e}")),
            false => Ok(None),
        };
        let spawned = made.and(socket).and_then(|socket| {
            draugr::spawn_direct(b, &job, &opts)
                .map(|child| (child, socket))
                .map_err(|e| format!("{}: {e}", spec.argv[0]))
        });
        match spawned {
            Err(e) => seen.setup = Some(e),
            Ok((mut child, socket)) => {
                let stream = match (socket, child.stdin.take(), child.stdout.take()) {
                    (Some(s), Some(i), Some(o)) => match relay::Relay::start(dir, s, i, o) {
                        Ok(r) => Some(r),
                        Err(e) => {
                            seen.setup = Some(format!("the debug stream: {e}"));
                            drop(child.kill());
                            None
                        }
                    },
                    _ => None,
                };
                // the loop waits for a word, not a tick: the command's end (a pidfd), a file made in the attempt's folder
                // (the scheduler's kill reason) and a write of the slice's `memory.events` (a limit counted); the three
                // bounds that have no event are in `jobwait`
                let traced = spec.helper.as_ref().is_some_and(|h| h.record.is_some());
                let wait = job_wait(child.id(), helper.as_ref().filter(|_| traced))
                  .map_err(|e| {
                      annall::eline!("sleipnir job-exec: no pidfd for the job ({e}): its end is looked for every {:?}", jobwait::NO_PIDFD_EVERY);
                  })
                  .ok();
                if let Some(w) = &wait {
                    if let Err(e) = w.watch_made(dir) {
                        annall::eline!(
                            "sleipnir job-exec: no watch of the attempt's folder ({e}): a kill reason is read at the next bound"
                        );
                    }
                    if let Some(d) = slice_dir
                        && let Err(e) = w.watch_written(&d.join("memory.events"))
                    {
                        annall::eline!(
                            "sleipnir job-exec: no watch of memory.events ({e}): a limit counted is read at the next bound"
                        );
                    }
                }
                loop {
                    match child.try_wait() {
                        Ok(Some(st)) => {
                            seen.exit_code = st.code();
                            seen.signal = st.signal();
                            break;
                        }
                        Ok(None) => {}
                        Err(e) => {
                            seen.setup = Some(format!("waiting for the job: {e}"));
                            break;
                        }
                    }
                    // this look at the slice (at each word, and at most every `PEAK_EVERY`) also feeds the job's peak
                    let looked = slice
                        .as_ref()
                        .ok()
                        .and_then(|d| CgroupStat::read(b, d).ok());
                    if let Some(s) = &looked {
                        seen.mem_peak = seen.mem_peak.max(s.need_with_swap_bytes());
                    }
                    if looked.is_some_and(|s| killed(&s)) {
                        seen.oom_kill = true;
                        break;
                    }
                    // frozen time is not run time: the controller's record says how long the job was frozen, and the
                    // box and the progress guard leave that time out (a write of the record wakes this wait)
                    let ctl = Control::read(b, dir);
                    let boxed = time_box(spec.timeout_s, &ctl, wall_ms());
                    if t0.elapsed() >= boxed {
                        seen.timed_out = true;
                        break;
                    }
                    let at = t0.elapsed();
                    if !ctl.held() && ctl.frozen_ms != thawed_ms {
                        // a thaw: the guard starts again from now, so the frozen time is no stall
                        thawed_ms = ctl.frozen_ms;
                        last = progress::read(b, at, slice_dir, &logs, &last);
                        tracker = Tracker::new(last);
                        next = at + period;
                    }
                    if !ctl.held() && at >= next {
                        next = at + period;
                        last = progress::read(b, at, slice_dir, &logs, &last);
                        let stopped = tracker.see(last, &limits);
                        // the job used CPU above the guard's floor in this window: `serve` tells the hub (it is life)
                        if tracker.busy(&limits) {
                            let ms = stund::wall()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map_or(0, |d| d.as_millis());
                            if let Err(e) = write_atomic(b, dir, ACTIVE, ms.to_string().as_bytes())
                            {
                                annall::eline!("sleipnir job-exec: {ACTIVE}: {e}");
                            }
                        }
                        if let Some(stop) = stopped {
                            // the report and the log line first, then the reason: the kill below names it
                            stuck(b, dir, spec, &stop, slice_dir);
                        }
                    }
                    // a traced job whose recorder is gone cannot go on: each notified call of its tree gets `ENOSYS`, and a
                    // thread that ends then spins (docs/develop/njosn.md, "A listener that dies")
                    seen.recorder_gone = traced && recorder_ended(helper.as_mut());
                    if seen.recorder_gone || eitri::fs::present(b, dir.join(KILL_REASON)) {
                        // the scheduler or the disk watch stops the job: its reason is written, the verdict names it
                        seen.stopped = true;
                        drop(child.kill());
                        if let Ok(st) = child.wait() {
                            seen.exit_code = st.code();
                            seen.signal = st.signal();
                        }
                        break;
                    }
                    // wait for the next word; the bounds with no event are the guard's next reading, the time box and the
                    // look at the job's memory ([`jobwait::PEAK_EVERY`])
                    let within = wait_bound(t0.elapsed(), next, boxed, ctl.held());
                    match &wait {
                        Some(w) => {
                            w.until(b, within);
                        }
                        // timer: deadline — a kernel with no pidfd gives the job's end no event; the wait is the loop's bound
                        None => stund::sleep_blocking(within.min(jobwait::NO_PIDFD_EVERY)),
                    }
                }
                if let Some(s) = stream {
                    s.finish(b);
                }
            }
        }
    }
    if commanded {
        rows.push(phases::row(name::COMMAND, &command_lap));
    }
    // the container has ended: the layers of the runner's own are unmounted (`volatile`: no sync, milliseconds) before
    // the results are read from their uppers and the store of results keeps or drops them
    if let Some(o) = &spec.own {
        jord::linux::ownmount::unmount_all(b, &o.mounts);
    }
    let results_lap = stund::Lap::start();
    let mut recorded = None;
    if let Some(h) = helper {
        let ended = h.end();
        // a traced job whose helper left no recording lost it: the run is not a fair sample
        if spec.helper.as_ref().is_some_and(|h| h.record.is_some()) {
            match ended.recorded {
                Some(r) if !ended.died => recorded = Some(r),
                _ => seen.recorder_gone = true,
            }
        }
    }
    let after = slice
        .as_ref()
        .ok()
        .and_then(|d| CgroupStat::read(b, d).ok())
        .unwrap_or_default();
    let disk_end = slice.as_ref().ok().map(|d| disk_end(b, d, &after));
    let work_after = work_dir
        .as_deref()
        .and_then(|d| CgroupStat::read(b, d).ok())
        .unwrap_or_default();
    seen.oom |= after.oom > before.oom;
    seen.oom_kill |= killed(&after);
    seen.work_oom = work_after.oom > work_before.oom;
    // a SIGKILL that no limit counted and nothing of ours sent: ask podman whether somebody killed the container
    let sigkilled = seen.exit_code == Some(128 + 9) || seen.signal == Some(9);
    if sigkilled
        && !seen.oom
        && !seen.oom_kill
        && !seen.stopped
        && !seen.timed_out
        && seen.setup.is_none()
        && read_kill_reason(b, dir).is_none()
    {
        // oomd marks the cgroup it kills: its mark first, and the sender is asked for only when it is not oomd's
        seen.oomd_marked =
            slice_dir.is_some_and(|d| oomd_marked(b, d, OOMD_DEPTH, &|p, n| xattr_count(b, p, n)));
        if !seen.oomd_marked {
            seen.killer = who_killed(
                b,
                Path::new("podman"),
                spec.helper.as_ref().and_then(|h| h.container.as_deref()),
                t0.elapsed(),
            );
        }
    }
    let stop_slice = seen.oom || seen.oom_kill || seen.timed_out || seen.stopped;
    let mut result = judge_run(b, dir, spec, &seen, &before, &after, t0.elapsed());
    result.recorded = recorded;
    result.disk_end = disk_end;
    result.peaks = end_peaks(b, peaks);
    // the per-process peaks are a lower bound that a short spike between two looks cannot escape
    let biggest = result.peaks.iter().map(|p| p.peak_mib).max().unwrap_or(0);
    result.mem_peak_mib = result.mem_peak_mib.max(biggest);
    // the stats command ran in the job's container after the job's own command; they never change the verdict
    result.cache = spec
        .cache_stats
        .as_ref()
        .and_then(|p| crate::jobs::cachestats::of_file(b, p));
    // the rows the runner's serve noted before the launch, then this part's own
    result.phases = phases::read(b, dir);
    result.phases.extend(rows);
    result
        .phases
        .push(phases::row(name::RESULTS_WRITE, &results_lap));
    if let Err(e) = result.write(b, dir) {
        annall::eline!("sleipnir job-exec: result.json: {e}");
    }
    // the limits set on the job's slice at launch go with the job (one runtime drop-in per job otherwise)
    if let Err(e) = slices::revert(b, &spec.slice) {
        annall::eline!("sleipnir job-exec: reverting the slice: {e}");
    }
    if stop_slice {
        // the job is one OOM group: the rest of it (its other containers, the podman client) goes with it, and
        // job-exec with them, now that the verdict is written
        if let Err(e) = slices::stop(b, &spec.slice) {
            annall::eline!("sleipnir job-exec: stopping the slice: {e}");
        }
    }
    // what the stage wrote in its tree goes with the attempt, now that its report is read
    if let Some(o) = &spec.overlay {
        jord::linux::overlay::remove(b, o);
    }
    result
}

/// The progress guard's limits for SPEC: its stall and silent limits or the defaults; the wall is its time box (the
/// timeout above ends it first, as `timeout`).
fn guard_limits(spec: &JobExec) -> GuardLimits {
    let off = spec.debug.then_some(u64::from(u32::MAX));
    GuardLimits {
        stall_s: off.or(spec.stall_s).unwrap_or(progress::STALL_S),
        silent_s: off.or(spec.silent_s).unwrap_or(progress::SILENT_S),
        cpu_s: spec.cpu_s.filter(|_| !spec.debug),
        cpu_runs: spec.cpu_runs,
        ..GuardLimits::defaults(spec.timeout_s.max(1))
    }
}

/// A line of job-exec's own at the end of the attempt's LOG.
pub(crate) fn note_in_log(b: &saman::Blocking, log: &Path, line: &str) {
    use std::io::Write;
    if let Ok(mut f) = eitri::open_append(b, std::path::Path::new(&log), None)
        && let Err(e) = writeln!(f, "{}{line}", forseti::classify::RUNNER_NOTE)
    {
        annall::eline!("sleipnir job-exec: {line}: {e}");
    }
}

/// The progress guard stops the job for STOP: `stuck.txt`, the log's line, then the kill reason `infra: stuck
/// (<rule>)`, which ends the job and its slice.
fn stuck(
    b: &saman::Blocking,
    dir: &Path,
    spec: &JobExec,
    stop: &progress::Stop,
    slice: Option<&Path>,
) {
    use std::io::Write;
    if let Err(e) = progress::stuck_report(b, dir, stop, slice, &spec.log) {
        annall::eline!("sleipnir job-exec: the stuck report: {e}");
    }
    if let Ok(mut f) = eitri::open_append(b, std::path::Path::new(&spec.log), None)
        && let Err(e) = writeln!(f, "{}", progress::log_line(stop))
    {
        annall::eline!("sleipnir job-exec: the stuck line: {e}");
    }
    if let Err(e) = kill_reason(b, dir, &format!("infra: {}", progress::verdict_text(stop))) {
        annall::eline!("sleipnir job-exec: the kill reason: {e}");
    }
}

/// A sampler of the job's processes ([`super::peaks`]); `/proc` is Linux's, so a Mac's job has none.
#[cfg(target_os = "linux")]
type PeakWatch = super::peaks::Watch;
#[cfg(not(target_os = "linux"))]
type PeakWatch = ();

#[cfg(target_os = "linux")]
fn start_peaks(slice: Option<&Path>, pattern: Option<&str>) -> Option<PeakWatch> {
    super::peaks::watch(slice?.to_path_buf(), pattern)
}

#[cfg(not(target_os = "linux"))]
fn start_peaks(_slice: Option<&Path>, _pattern: Option<&str>) -> Option<PeakWatch> {
    None
}

#[cfg(target_os = "linux")]
fn end_peaks(b: &saman::Blocking, w: Option<PeakWatch>) -> Vec<crate::jobs::result::Peak> {
    w.map(|w| w.end(b)).unwrap_or_default()
}

#[cfg(not(target_os = "linux"))]
fn end_peaks(_b: &saman::Blocking, _w: Option<PeakWatch>) -> Vec<crate::jobs::result::Peak> {
    vec![]
}

/// The word a command artifact's steps script writes to the log before each step, when it has more than one
/// (`drgnx-step N of M`): [`crate::artifact::command::container_argv`].
const STEP_MARK: &str = "drgnx-step ";
/// The most lines, and the most bytes, of output a [`StepEnd`] keeps.
const TAIL_LINES: usize = 20;
const TAIL_BYTES: usize = 4096;

/// The step a failed attempt ended in, from its LOG: the last step mark names it (step 1 of 1 when there is none), and
/// what follows the mark, less the marks themselves, is its output: the last [`TAIL_LINES`] lines that fit in
/// [`TAIL_BYTES`].
fn step_end(log: &[u8], exit: Option<i32>, signal: Option<i32>) -> crate::jobs::result::StepEnd {
    let text = String::from_utf8_lossy(log);
    let (mut index, mut of) = (1, 1);
    let mut lines: Vec<&str> = vec![];
    for l in text.lines() {
        if let Some(rest) = l.strip_prefix(STEP_MARK)
            && let Some((n, m)) = rest.split_once(" of ")
            && let (Ok(n), Ok(m)) = (n.trim().parse::<u32>(), m.trim().parse::<u32>())
        {
            (index, of) = (n, m);
            lines.clear();
            continue;
        }
        lines.push(l);
    }
    let mut tail: Vec<String> = vec![];
    let mut bytes = 0;
    for l in lines.iter().rev().take(TAIL_LINES) {
        if bytes + l.len() > TAIL_BYTES {
            break;
        }
        bytes += l.len();
        tail.push((*l).to_string());
    }
    tail.reverse();
    crate::jobs::result::StepEnd {
        index,
        of,
        exit,
        signal,
        tail,
    }
}

fn judge_run(
    b: &saman::Blocking,
    dir: &Path,
    spec: &JobExec,
    seen: &Seen,
    before: &CgroupStat,
    after: &CgroupStat,
    wall: Duration,
) -> ResultJson {
    // the preset's report when it names one (where the stage wrote it), else the log
    let (text, missing) = jord::linux::overlay::report_text(b, spec.report.as_ref(), &spec.log);
    if let Some(why) = &missing {
        note_in_log(b, &spec.log, why);
    }
    let parsed = parse::parse(
        &spec.parser,
        &text.unwrap_or_else(|| read_log(b, &spec.log)),
    );
    let reason = read_kill_reason(b, dir);
    // the verdict follows `memory.events` only (spec 5.3.7): the job's own `oom` is an `oom`; the kernel's kill with no
    // `oom` of the job, in a work slice whose `oom` grew, is a crowd's stop (`contention-oom`, no censored row)
    let contention = seen.oom_kill && !seen.oom && seen.work_oom;
    let oom = seen.oom || (seen.oom_kill && !contention);
    // a key that never came is the runner's failure, known from the helper's record, never from the exit code alone
    let key_missed = eitri::fs::present(b, dir.join(KEY_TIMEOUT));
    let ev = ExitEvidence {
        evicted: reason.as_deref() == Some(EVICTED),
        kill_reason: match (&seen.setup, reason) {
            (Some(_), _) => Some(infra::SETUP.to_string()),
            (None, Some(r)) if r != EVICTED => Some(r),
            (None, None) if key_missed => Some(format!("infra: {}", infra::KEY_NOT_DELIVERED)),
            // the recorder of a traced job ended before the job: its recording is gone
            (None, None) if seen.recorder_gone => Some(format!("infra: {}", infra::RECORDER)),
            _ => None,
        },
        oom_kill_grew: oom,
        contention_oom: contention,
        oomd_line: None,
        oomd_marked: seen.oomd_marked,
        killer: seen.killer.clone(),
        signal: seen.signal,
        exit_code: seen.exit_code,
        timed_out: seen.timed_out,
        parsed: parsed
            .counts_rows
            .then(|| parse::judge(&parsed, &spec.expect)),
    };
    // a paused or evicted run's red may be ours, not the job's: suspect, to be run again undisturbed
    let disturbed = eitri::fs::present(b, dir.join(DISTURBED));
    let verdict = match forseti::classify::classify(&ev) {
        Verdict::Red if disturbed => {
            Verdict::Suspect("disturbed: paused or evicted while it ran".into())
        }
        // a report the preset names and the stage did not write: said in its log, and the stage's red when it must show
        // rows (every stage of a preset carries the report; a build or a lint never writes one)
        // (its rows' shortfall alone would read as a suspect run, run again for nothing)
        Verdict::Pass | Verdict::Suspect(_)
            if missing.is_some() && spec.expect.min_ran.is_some_and(|n| n > 0) =>
        {
            Verdict::Red
        }
        v => v,
    };
    let infra = match &verdict {
        Verdict::Infra(why) => Some(format!("infra: {why}")),
        _ => None,
    };
    if let Some(why) = &seen.setup {
        annall::eline!("sleipnir job-exec: {why}");
    }
    let rows: Vec<RowResult> = parsed
        .rows
        .iter()
        .map(|r| RowResult::of(r, spec.attempt, &spec.machine))
        .collect();
    let step = (!matches!(verdict, Verdict::Pass | Verdict::Cached(_)))
        .then(|| step_end(&read_log(b, &spec.log), seen.exit_code, seen.signal));
    ResultJson {
        verdict,
        step,
        infra,
        counts: parsed.counts,
        failing: parsed.failing(),
        rows,
        machine: spec.machine.clone(),
        grant: spec.grant,
        wall_s: wall.as_secs_f64(),
        cpu_s: after.cpu_usec.saturating_sub(before.cpu_usec) as f64 / 1e6,
        // the need peak; only a job that hit its own limit (`oom`) held at least the limit live at the end (`memory.max`
        // read then, which the grant may no longer name): the looks every TICK miss a spike that reaches it between two
        // of them, and a row that learned less would size the next run under the cap that killed this one
        mem_peak_mib: seen
            .mem_peak
            .max(after.need_with_swap_bytes())
            .max(if seen.oom { after.limit } else { 0 })
            / (1024 * 1024),
        peak_with_cache_mib: after.peak / (1024 * 1024),
        io_mib: after
            .io
            .sum()
            .saturating_sub(before.io.sum())
            .div_ceil(1024 * 1024),
        written_mib: after
            .io
            .written
            .saturating_sub(before.io.written)
            .div_ceil(1024 * 1024),
        disk_end: None,
        mem_overshoot_mib: None,
        peaks: vec![],
        cache: None,
        recorded: None,
        phases: vec![],
        disturbed,
        log: spec.log.display().to_string(),
    }
}

/// How long job-exec's wait may last at AT (the job's run time): the look at the job's memory
/// ([`jobwait::PEAK_EVERY`]), the time box BOXED and the progress guard's next reading NEXT, which a FROZEN job does not
/// read: its reading is no bound (it stays in the past while the job is frozen, and a bound of zero is a spin). The thaw
/// writes the `control` record, a file moved into the attempt's folder, which wakes the wait.
fn wait_bound(at: Duration, next: Duration, boxed: Duration, frozen: bool) -> Duration {
    let guard = if frozen {
        Duration::MAX
    } else {
        next.saturating_sub(at)
    };
    jobwait::PEAK_EVERY.min(guard).min(boxed.saturating_sub(at))
}

#[cfg(test)]
mod tests {
    use super::*;

    mod oom;
    #[cfg(target_os = "linux")]
    mod rk;

    /// [D] The end of a job has its slice's own counters, from a folder with the kernel's files: the time that ALL its
    /// processes waited (`full`, not `some`), and what it read and wrote, each apart.
    #[test]
    fn the_end_of_a_job_has_its_slices_disk_counters() {
        saman::entry(|b| {
            let clock =
                stund::Manual::with_wall(std::time::UNIX_EPOCH + Duration::from_millis(5_250));
            let _clock = clock.on_this_thread();
            let d = tempfile::tempdir().unwrap();
            let file = |name: &str, text: &str| {
                eitri::replace_file(b, &d.path().join(name), text.as_bytes()).unwrap();
            };
            file("memory.current", "0\n");
            file(
                "io.stat",
                "4095:1 rbytes=3000 wbytes=500 rios=3 wios=1 dbytes=0 dios=0\n",
            );
            let zero = "avg10=0.00 avg60=0.00 avg300=0.00";
            let pressure = format!("some {zero} total=9000\nfull {zero} total=4000\n");
            file(psi::Kind::Io.cgroup_name(), &pressure);
            let after = CgroupStat::read(b, d.path()).unwrap();
            let end = DiskEnd {
                at_ms: 5_250,
                wait_us: 4000,
                read: 3000,
                written: 500,
            };
            assert_eq!(disk_end(b, d.path(), &after), end);
        })
        .unwrap();
    }

    /// [D] pure (the freeze hang of 2026-12-21: job-exec's main thread spun at 83 % of a core while its job was frozen)
    /// A frozen job's guard is not read, so its passed reading is no bound: the wait still waits (the look at the memory,
    /// the box); an unfrozen job's passed reading is due at once.
    #[test]
    fn a_frozen_jobs_wait_never_spins_on_the_guards_passed_reading() {
        let (at, next, boxed) = (
            Duration::from_secs(100),
            Duration::from_secs(60),
            Duration::from_secs(3600),
        );
        assert_eq!(wait_bound(at, next, boxed, true), jobwait::PEAK_EVERY);
        assert_eq!(wait_bound(at, next, boxed, false), Duration::ZERO);
        // the box bounds a frozen job's wait too
        let near = Duration::from_millis(100_300);
        assert_eq!(wait_bound(at, next, near, true), Duration::from_millis(300));
    }

    fn spec(log: &Path) -> JobExec {
        JobExec {
            id: "a3f".into(),
            attempt: 1,
            machine: "desk".into(),
            slice: "t-work-a3f.slice".into(),
            argv: vec!["true".into()],
            env: vec![],
            cwd: None,
            log: log.to_path_buf(),
            state_logs: vec![],
            overlay: None,
            report: None,
            keyed: false,
            parser: Parser::Tap,
            expect: Expect::default(),
            grant: Grant {
                cores: 1,
                mem_cap_mib: 512,
                reserve_mib: 256,
            },
            timeout_s: 60,
            stall_s: None,
            silent_s: None,
            cpu_s: None,
            cpu_runs: 0,
            unit_from_argv: None,
            helper: None,
            cache_stats: None,
            no_trace: None,
            own: None,
            debug: false,
        }
    }

    /// [D] (D1) A failed attempt says which step ended it: the number and the count the steps' script wrote in the log
    /// before each step (`drgnx-step N of M`), the exit, and the last lines of the output after the marks. A job of one
    /// command, with no marks, is step 1 of 1; a pass has no step.
    #[test]
    fn a_failed_step_writes_its_number_exit_and_tail() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let log = d.path().join("a3f.1.log");
            let said = "drgnx-step 1 of 3\nfine\ndrgnx-step 2 of 3\nboom\n";
            eitri::replace_file(b, std::path::Path::new(&log), said.as_bytes()).unwrap();
            let s = spec(&log);
            let st = CgroupStat::default();
            let exited = |c: i32| Seen {
                exit_code: Some(c),
                ..Default::default()
            };
            let r = judge_run(
                b,
                d.path(),
                &s,
                &exited(7),
                &st,
                &st,
                Duration::from_secs(1),
            );
            let step = r.step.expect("a red attempt names its step");
            assert_eq!(
                (step.index, step.of, step.exit, step.signal),
                (2, 3, Some(7), None)
            );
            assert_eq!(step.tail.last().map(String::as_str), Some("boom"));
            assert!(
                step.tail.iter().all(|l| !l.starts_with("drgnx-step")),
                "the marks are not output: {:?}",
                step.tail
            );
            // one command, no marks
            eitri::replace_file(b, std::path::Path::new(&log), "oops\n".as_bytes()).unwrap();
            let r = judge_run(
                b,
                d.path(),
                &s,
                &exited(1),
                &st,
                &st,
                Duration::from_secs(1),
            );
            let step = r.step.expect("step 1 of 1");
            assert_eq!((step.index, step.of), (1, 1));
            // a pass has none
            let r = judge_run(
                b,
                d.path(),
                &s,
                &exited(0),
                &st,
                &st,
                Duration::from_secs(1),
            );
            assert_eq!(r.step, None);
        })
        .unwrap();
    }

    /// A `podman` that prints OUT for any call and exits CODE, as a file in DIR.
    fn fake_podman(b: &saman::Blocking, dir: &Path, out: &str, code: i32) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join("podman");
        let body = format!("#!/bin/sh\nprintf '%s' '{out}'\nexit {code}\n");
        eitri::replace_file(b, std::path::Path::new(&p), body.as_bytes()).unwrap();
        eitri::fs::set_permissions(b, &p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    /// [D] (proof run 10j: the slot guard's `podman kill` of the job's container read as `infra: oomd/killed`) A command
    /// that ended 137 with no limit counted and no reason of ours is a kill from outside. When `podman events` has a
    /// `kill` event for the job's container, the reason names it; with no event, no container or events that cannot be
    /// read, the sender is unknown. It is never oomd's.
    #[test]
    fn a_kill_from_outside_names_podmans_kill_event_or_says_the_sender_is_unknown() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let name = Some("bld-run-4f2a");
            let any = Duration::from_secs(3);
            let killed = fake_podman(b, d.path(), "kill bld-run-4f2a", 0);
            assert_eq!(
                who_killed(b, &killed, name, any).as_deref(),
                Some("podman kill of bld-run-4f2a")
            );
            // no container, no event, a failed call: nobody is named
            assert_eq!(who_killed(b, &killed, None, any), None);
            let quiet = fake_podman(b, d.path(), "", 0);
            assert_eq!(who_killed(b, &quiet, name, any), None);
            let other = fake_podman(b, d.path(), "died bld-run-4f2a", 0);
            assert_eq!(who_killed(b, &other, name, any), None);
            let broken = fake_podman(b, d.path(), "kill bld-run-4f2a", 125);
            assert_eq!(who_killed(b, &broken, name, any), None);
            assert_eq!(
                who_killed(b, &d.path().join("none"), name, any),
                None,
                "no podman at all"
            );
            // the verdict names what was found
            let log = d.path().join("a3f.1.log");
            eitri::replace_file(b, std::path::Path::new(&log), "Checking foo\n".as_bytes())
                .unwrap();
            let s = spec(&log);
            let judge = |killer: Option<&str>| {
                let seen = Seen {
                    exit_code: Some(137),
                    killer: killer.map(str::to_string),
                    ..Default::default()
                };
                judge_run(
                    b,
                    d.path(),
                    &s,
                    &seen,
                    &CgroupStat::default(),
                    &CgroupStat::default(),
                    Duration::from_secs(1),
                )
            };
            assert_eq!(
                judge(Some("podman kill of bld-run-4f2a")).infra.as_deref(),
                Some("infra: killed from outside: podman kill of bld-run-4f2a")
            );
            assert_eq!(
                judge(None).infra.as_deref(),
                Some("infra: killed from outside (sender unknown)")
            );
        })
        .unwrap();
    }

    /// [D] (the manager's review of item 23: oomd is detected, not left unnamed) systemd-oomd marks the cgroup it kills
    /// with the xattrs `user.oomd_ooms` and `user.oomd_kill`. A mark on the job's cgroup or on one under it, to the depth
    /// looked at, makes the kill oomd's, and its absence does not; the kernel's xattr is read as a count; the verdict of a
    /// SIGKILL with the mark is `infra: oomd/killed`, whoever else is named.
    #[test]
    fn oomds_xattr_on_the_jobs_cgroup_makes_a_kill_oomds() {
        use std::cell::RefCell;
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let deep = d.path().join("job.service/libpod-x.scope/payload");
            eitri::fs::create_dir_all(b, &deep).unwrap();
            let marked = RefCell::new(Vec::<(PathBuf, &str)>::new());
            let read = |p: &Path, n: &str| -> u64 {
                u64::from(marked.borrow().iter().any(|(m, name)| m == p && *name == n))
            };
            assert!(!oomd_marked(b, d.path(), OOMD_DEPTH, &read), "no mark");
            // the mark is on the cgroup three levels down, by either name
            for name in OOMD_XATTRS {
                marked.borrow_mut().clear();
                marked.borrow_mut().push((deep.clone(), name));
                assert!(oomd_marked(b, d.path(), OOMD_DEPTH, &read), "{name}");
                // too deep for the look
                assert!(
                    !oomd_marked(b, d.path(), 2, &read),
                    "{name} below the depth"
                );
            }
            // on the slice itself
            marked.borrow_mut().clear();
            marked
                .borrow_mut()
                .push((d.path().to_path_buf(), "user.oomd_kill"));
            assert!(oomd_marked(b, d.path(), 0, &read));
            // another xattr is nothing
            marked
                .borrow_mut()
                .push((d.path().to_path_buf(), "user.other"));
            marked.borrow_mut().remove(0);
            assert!(!oomd_marked(b, d.path(), OOMD_DEPTH, &read));

            // the file system's own xattr, read as a count (set here as oomd sets it)
            let cg = d.path().join("job.service");
            assert_eq!(xattr_count(b, &cg, "user.oomd_kill"), 0, "not set");
            rustix::fs::setxattr(&cg, "user.oomd_kill", b"3", rustix::fs::XattrFlags::empty())
                .expect("the temp folder's file system holds user xattrs");
            assert_eq!(xattr_count(b, &cg, "user.oomd_kill"), 3);
            assert!(oomd_marked(b, d.path(), OOMD_DEPTH, &|p, n| xattr_count(
                b, p, n
            )));

            // the verdict: oomd's, with or without a sender found
            let log = d.path().join("a3f.1.log");
            eitri::replace_file(b, std::path::Path::new(&log), "Checking foo\n".as_bytes())
                .unwrap();
            let s = spec(&log);
            for killer in [None, Some("podman kill of x".to_string())] {
                let seen = Seen {
                    exit_code: Some(137),
                    oomd_marked: true,
                    killer,
                    ..Default::default()
                };
                let r = judge_run(
                    b,
                    d.path(),
                    &s,
                    &seen,
                    &CgroupStat::default(),
                    &CgroupStat::default(),
                    Duration::from_secs(1),
                );
                assert_eq!(r.verdict, Verdict::Infra(infra::OOMD_KILLED.into()));
            }
        })
        .unwrap();
    }

    /// [D] pure: only a `kill` status line is a kill event.
    #[test]
    fn only_a_kill_status_line_is_a_kill_event() {
        assert_eq!(
            kill_event("kill bld-run-1\n", "bld-run-1").as_deref(),
            Some("podman kill of bld-run-1")
        );
        assert_eq!(kill_event("died bld-run-1\nkilled x\n", "bld-run-1"), None);
        assert_eq!(kill_event("", "bld-run-1"), None);
    }

    /// [D] The helper's record of a key request that timed out makes the attempt `infra: key not delivered`, whatever
    /// the command's exit (75 from drgnx-key, or the command's own failure after it); a written kill reason still
    /// wins, and an exit of 75 without the record is the job's own.
    #[test]
    fn a_key_timeout_record_is_infra_key_not_delivered() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let log = d.path().join("a3f.1.log");
            eitri::replace_file(b, std::path::Path::new(&log), "".as_bytes()).unwrap();
            let s = spec(&log);
            let st = CgroupStat::default();
            let exited = |c: i32| Seen {
                exit_code: Some(c),
                ..Default::default()
            };
            let judge =
                |seen: &Seen| judge_run(b, d.path(), &s, seen, &st, &st, Duration::from_secs(1));
            assert_eq!(
                judge(&exited(75)).verdict,
                Verdict::Red,
                "75 alone is the job's"
            );
            eitri::replace_file(
                b,
                std::path::Path::new(&d.path().join(KEY_TIMEOUT)),
                "TOKEN\n".as_bytes(),
            )
            .unwrap();
            for code in [75, 1] {
                let r = judge(&exited(code));
                assert_eq!(
                    (r.verdict, r.infra.as_deref()),
                    (
                        Verdict::Infra("key not delivered".into()),
                        Some("infra: key not delivered")
                    )
                );
            }
            kill_reason(b, d.path(), "infra: disk").unwrap();
            assert_eq!(judge(&exited(75)).verdict, Verdict::Infra("disk".into()));
        })
        .unwrap();
    }

    /// [D] (step 9: the preset's report was never read; the junit parser read the log, which holds no XML) the rows
    /// come from the report the stage wrote; a stage that exits 0 without writing it is red when it must show rows
    /// (`min_ran`), its log saying which. (Step 9 again: every stage of a preset carries its report, and a build or a lint
    /// never writes one, so one that needs no rows keeps its exit's verdict, the log naming the report.)
    #[test]
    fn the_rows_come_from_the_report_and_a_missing_one_is_red() {
        saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("a3f.1.log");
        eitri::replace_file(b, std::path::Path::new(&log), "collected 2 items\n".as_bytes()).unwrap();
        let mut s = spec(&log);
        s.parser = Parser::from_name("junit").unwrap();
        let host = d.path().join("tree.upper/junit.xml");
        s.report = Some(jord::linux::overlay::ReportFile {
            rel: "junit.xml".into(),
            host: host.clone(),
        });
        let st = CgroupStat::default();
        let ok = Seen {
            exit_code: Some(0),
            ..Default::default()
        };
        let r = judge_run(b, d.path(), &s, &ok, &st, &st, Duration::from_secs(1));
        assert_eq!(r.verdict, Verdict::Pass, "no rows asked: the exit decides");
        let said = eitri::read_string(b, std::path::Path::new(&log), eitri::SMALL_FILE).unwrap();
        assert!(said.contains("junit.xml"), "the log names it: {said}");
        s.expect.min_ran = Some(1);
        let r = judge_run(b, d.path(), &s, &ok, &st, &st, Duration::from_secs(1));
        assert_eq!(r.verdict, Verdict::Red, "rows asked, no report");
        eitri::fs::create_dir_all(b, host.parent().unwrap()).unwrap();
        eitri::replace_file(b, std::path::Path::new(&host), AsRef::<[u8]>::as_ref(&r#"<testsuites><testsuite name="t" tests="1"><testcase classname="a" name="b"/></testsuite></testsuites>"#))
        .unwrap();
        let r = judge_run(b, d.path(), &s, &ok, &st, &st, Duration::from_secs(1));
        assert_eq!((&r.verdict, r.rows.len()), (&Verdict::Pass, 1), "{r:?}");
    }).unwrap();
    }

    /// [D] A paused or evicted run is disturbed: its red is `Suspect` (to be run again undisturbed), its pass and its
    /// eviction stay what they are, and the result says it was disturbed; an undisturbed red stays red.
    #[test]
    fn disturbed_red_is_suspect() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let log = d.path().join("a3f.1.log");
            eitri::replace_file(
                b,
                std::path::Path::new(&log),
                "ok 1 a\nnot ok 2 b\n".as_bytes(),
            )
            .unwrap();
            let s = spec(&log);
            let st = CgroupStat::default();
            let exited = |c: i32| Seen {
                exit_code: Some(c),
                ..Default::default()
            };
            let judge =
                |seen: &Seen| judge_run(b, d.path(), &s, seen, &st, &st, Duration::from_secs(1));
            let r = judge(&exited(101));
            assert_eq!((r.verdict, r.disturbed), (Verdict::Red, false));
            disturbed(b, d.path(), "paused").unwrap();
            let r = judge(&exited(101));
            assert!(
                matches!(r.verdict, Verdict::Suspect(ref why) if why.contains("disturbed")),
                "{:?}",
                r.verdict
            );
            assert!(r.disturbed);
            assert_eq!(r.failing, ["b"], "the rows are still reported");
            eitri::replace_file(b, std::path::Path::new(&log), "ok 1 a\n".as_bytes()).unwrap();
            let r = judge(&exited(0));
            assert_eq!((r.verdict, r.disturbed), (Verdict::Pass, true));
            kill_reason(b, d.path(), EVICTED).unwrap();
            let killed = Seen {
                signal: Some(9),
                ..Default::default()
            };
            let r = judge(&killed);
            assert_eq!((r.verdict, r.disturbed), (Verdict::Shed, true));
        })
        .unwrap();
    }

    /// [D] A reason written before a kill names the verdict, whatever the exit and the rows say; an eviction stays an
    /// eviction; without one, the rows and the exit decide.
    #[test]
    fn a_written_kill_reason_wins() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let log = d.path().join("a3f.1.log");
            eitri::replace_file(
                b,
                std::path::Path::new(&log),
                "ok 1 a\nnot ok 2 b\n".as_bytes(),
            )
            .unwrap();
            let s = spec(&log);
            let st = CgroupStat::default();
            let killed = Seen {
                signal: Some(9),
                ..Default::default()
            };
            let exited = |c: i32| Seen {
                exit_code: Some(c),
                ..Default::default()
            };
            // no reason: the failed row makes it red
            let r = judge_run(
                b,
                d.path(),
                &s,
                &exited(101),
                &st,
                &st,
                Duration::from_secs(1),
            );
            assert_eq!(
                (r.verdict, r.failing),
                (Verdict::Red, vec!["b".to_string()])
            );
            kill_reason(b, d.path(), "infra: disk").unwrap();
            let r = judge_run(b, d.path(), &s, &killed, &st, &st, Duration::from_secs(1));
            assert_eq!(
                (r.verdict, r.infra.as_deref()),
                (Verdict::Infra("disk".into()), Some("infra: disk"))
            );
            assert_eq!(r.counts.failed, 1, "the rows are still reported");
            let r = judge_run(
                b,
                d.path(),
                &s,
                &exited(1),
                &st,
                &st,
                Duration::from_secs(1),
            );
            assert_eq!(r.verdict, Verdict::Infra("disk".into()));
            kill_reason(b, d.path(), EVICTED).unwrap();
            assert_eq!(
                judge_run(b, d.path(), &s, &killed, &st, &st, Duration::from_secs(1)).verdict,
                Verdict::Shed
            );
            // a setup refusal is infra: setup, never red
            eitri::fs::remove_file(b, d.path().join(KILL_REASON)).unwrap();
            let setup = Seen {
                setup: Some("memory.swap.max is max".into()),
                ..Default::default()
            };
            assert_eq!(
                judge_run(b, d.path(), &s, &setup, &st, &st, Duration::from_secs(1)).verdict,
                Verdict::Infra("setup".into())
            );
            // the job slice's OOM is the job's OOM
            let oom = Seen {
                oom: true,
                exit_code: Some(137),
                ..Default::default()
            };
            assert_eq!(
                judge_run(b, d.path(), &s, &oom, &st, &st, Duration::from_secs(1)).verdict,
                Verdict::Oom
            );
            // the spec round-trips through its file
            s.write(b, d.path()).unwrap();
            assert_eq!(JobExec::read(b, d.path()).unwrap(), s);
        })
        .unwrap();
    }

    /// [D] (the allocator design, 5.3.5, "Frozen time is not run time"): a job with a 600 s limit, frozen 120 s by the
    /// controller, has a box of 720 s; while it is frozen the box grows with the freeze. The record `serve` writes is what
    /// job-exec reads, through the file in the attempt's folder.
    #[test]
    fn frozen_time_is_not_run_time() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            assert_eq!(
                time_box(600, &Control::read(b, d.path()), 1_000_000),
                Duration::from_secs(600),
                "a job never frozen has its own box"
            );
            let thawed = Control {
                freezes: 1,
                acted: 1,
                frozen_ms: 120_000,
                ..Control::default()
            };
            thawed.write(b, d.path()).unwrap();
            let read = Control::read(b, d.path());
            assert_eq!(read, thawed);
            assert_eq!(time_box(600, &read, 1_000_000), Duration::from_secs(720));
            let frozen = Control {
                frozen_since_ms: Some(1_000_000),
                ..thawed
            };
            assert_eq!(
                time_box(600, &frozen, 1_030_000),
                Duration::from_secs(750),
                "a freeze that stands counts up to now"
            );
        })
        .unwrap();
    }

    /// [D] (desktop, 2026-12-22: two jobs the user had paused ended `infra: stuck (stall)` after 20 minutes) A user's pause
    /// holds the job as a freeze does: the guard does not read it, and its time is not run time, while it stands and after.
    #[test]
    fn a_users_pause_is_not_run_time() {
        let mut c = Control::default();
        assert!(!c.held());
        c.paused("you".into(), 1_000_000);
        assert!(c.held(), "the guard leaves a paused job alone");
        assert_eq!(time_box(600, &c, 1_030_000), Duration::from_secs(630));
        c.resumed(1_120_000);
        assert!(!c.held());
        assert_eq!(c.by_user, None);
        assert_eq!(c.frozen_ms, 120_000, "the guard starts again at the resume");
        assert_eq!(time_box(600, &c, 9_000_000), Duration::from_secs(720));
    }

    /// [D] The record of an attempt that runs while the runner is updated: what the runner before this one wrote (2026-12-28)
    /// reads as it was, frozen or paused by the user. A record that this one writes has the names that the older job-exec
    /// reads, and no other, so the way back works too.
    #[test]
    fn the_record_of_the_runner_before_reads_and_goes_back() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let frozen = serde_json::json!({
                "freezes": 6, "acted": 7, "slowed": true, "frozen_since_ms": 1_000_000, "frozen_ms": 120_000,
                "signal": "mem-full-work", "pct": 12, "need_mib": 4501, "for_prio": "P1", "disk_mbs": 180,
                "killed": false, "cool_until_ms": 0, "prio": "P3"
            });
            let paused = serde_json::json!({
                "freezes": 0, "acted": 0, "slowed": false, "frozen_since_ms": null, "frozen_ms": 120_000,
                "signal": null, "pct": 0, "need_mib": 0, "killed": false, "cool_until_ms": 0,
                "by_user": "you", "paused_since_ms": 1_000_000
            });
            for old in [frozen, paused] {
                let file = d.path().join(CONTROL);
                eitri::replace_file(b, &file, old.to_string().as_bytes()).unwrap();
                let read = Control::read(b, d.path());
                assert!(read.held(), "{read:?}");
                // 600 s of its own, 120 s of the pauses before and 30 s of this one
                assert_eq!(time_box(600, &read, 1_030_000), Duration::from_secs(750));
                read.write(b, d.path()).unwrap();
                let text = eitri::fs::read_to_string(b, &file).unwrap();
                let new: serde_json::Value = serde_json::from_str(&text).unwrap();
                // no job is paused for a priority any more: that one name is read and dropped
                let mut kept = old.clone();
                kept.as_object_mut().unwrap().remove("for_prio");
                assert_eq!(new, kept);
            }
            // a pause for a priority, which had no signal, is now a pause of the machine's controller, not of the user,
            // so the thaw rule lets the job go
            let priority = serde_json::json!({
                "freezes": 1, "acted": 0, "slowed": false, "frozen_since_ms": 1_000_000, "frozen_ms": 0,
                "signal": null, "pct": 0, "need_mib": 4501, "for_prio": "P1", "killed": false,
                "cool_until_ms": 0, "prio": "P3"
            });
            let file = d.path().join(CONTROL);
            eitri::replace_file(b, &file, priority.to_string().as_bytes()).unwrap();
            let read = Control::read(b, d.path());
            assert_eq!(read.frozen_since_ms, Some(1_000_000), "{read:?}");
            assert_eq!(read.by_user, None, "{read:?}");
            assert_eq!(read.signal, None, "{read:?}");
        })
        .unwrap();
    }

    const MIB: u64 = 1024 * 1024;

    /// [D] pure (the runners' memory sizing of 2026-12-13: a build's written files made `memory.peak` 22 GiB): a job
    /// whose cgroup shows a large page cache and a small anon peak is sized by the anon peak; `memory.peak` is kept as the
    /// diagnosis figure and never sizes.
    #[test]
    fn a_builds_page_cache_is_not_its_peak() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let s = spec(&d.path().join("a3f.1.log"));
            // the look in the middle of the job: 3 GiB of its own, 18 GiB of written files
            let mid = CgroupStat {
                anon: 2800 * MIB,
                kernel: 200 * MIB,
                file: 18 * 1024 * MIB,
                current: 21 * 1024 * MIB,
                peak: 22 * 1024 * MIB,
                ..Default::default()
            };
            // the look at the end: the job's own memory is gone, its files are still cached
            let after = CgroupStat {
                anon: 10 * MIB,
                file: 19 * 1024 * MIB,
                current: 19 * 1024 * MIB + 10 * MIB,
                peak: 22 * 1024 * MIB,
                ..Default::default()
            };
            let seen = Seen {
                exit_code: Some(0),
                mem_peak: mid.need_bytes(),
                ..Default::default()
            };
            let r = judge_run(
                b,
                d.path(),
                &s,
                &seen,
                &CgroupStat::default(),
                &after,
                Duration::from_secs(1),
            );
            assert_eq!(r.mem_peak_mib, 3000, "the job's own peak");
            assert_eq!(r.peak_with_cache_mib, 22 * 1024, "diagnosis only");
        })
        .unwrap();
    }

    /// [D] pure: what a job holds is `anon + kernel + shmem` of its cgroup, never its page cache; shared memory counts
    /// although `memory.stat` puts it in `file`; a kernel that has no `kernel` line gives what `memory.current` holds
    /// beyond `file` and `anon`.
    #[test]
    fn a_jobs_used_memory_is_anon_kernel_and_shmem() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let cg = d.path().join("cg");
            eitri::fs::create_dir_all(b, &cg).unwrap();
            let put = |f: &str, s: &str| {
                eitri::replace_file(b, std::path::Path::new(&cg.join(f)), s.as_bytes()).unwrap()
            };
            put("memory.current", &format!("{}\n", 5000 * MIB));
            put(
                "memory.stat",
                &format!(
                    "anon {}\nfile {}\nshmem {}\nkernel {}\n",
                    1000 * MIB,
                    3500 * MIB,
                    300 * MIB,
                    400 * MIB
                ),
            );
            let s = CgroupStat::read(b, &cg).unwrap();
            assert_eq!(s.need_mib(), 1700, "{s:?}");
            // no `kernel` line: current − file − anon
            put(
                "memory.stat",
                &format!("anon {}\nfile {}\nshmem 0\n", 1000 * MIB, 3500 * MIB),
            );
            let s = CgroupStat::read(b, &cg).unwrap();
            assert_eq!(s.need_mib(), 1500, "{s:?}");
        })
        .unwrap();
    }
}
