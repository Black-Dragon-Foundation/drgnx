//! The progress guard: whether a job still makes progress, from its cgroup and log readings (design §5.7).
//!
//! Pure policy. Its two hosts (job-exec on a runner, the hub's job supervision on its own machine) read the job's
//! slice and log once a minute and pass each [`Reading`] to a [`Tracker`]. Progress is new log bytes or a parsed row
//! (output), CPU above [`GuardLimits::cpu_floor`] of one core over the window since the last reading, or new IO
//! bytes. The rules, first hit wins:
//!
//! - **stall**: no output, no CPU above the floor and no IO for `stall_s`;
//! - **silent**: no output for `silent_s`, whatever the CPU (a livelock);
//! - **wall**: `wall_s` since the start (the time box: [`wall_limit`]).
//!
//! A stop is `infra: stuck (<rule>)` ([`verdict_text`]): not the job's fault, never red, never rerun. The hosts share
//! [`read`] and [`stuck_report`].

#[cfg(any(target_os = "linux", target_os = "macos"))]
use super::probe::CgroupStat;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The guard's limits, in seconds; `cpu_floor` is a share of one core.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GuardLimits {
    pub stall_s: u64,
    pub silent_s: u64,
    pub wall_s: u64,
    pub cpu_floor: f64,
    /// The CPU time the job may use, in CPU seconds, from its history ([`forseti::history::cpu_limit_s`]); none: no such
    /// limit (too little history, or a host that cannot read the CPU time of the job's processes). It counts the CPU
    /// since the job's last row, and only from its first row: a job whose report passes rows makes progress, whatever CPU
    /// its rows take, and the stretch before the first row (a build, warm or cold) is no work comparable across runs: the
    /// stall and silent rules guard it.
    pub cpu_s: Option<u64>,
    /// How many runs of its history [`GuardLimits::cpu_s`] came from, for the stop's words (0: not known).
    pub cpu_runs: u32,
}

/// The defaults (design §5.7): stall 20 min, silent 45 min, below 10 % of a core; the wall is the job's time box.
pub const STALL_S: u64 = 20 * 60;
pub const SILENT_S: u64 = 45 * 60;
pub const CPU_FLOOR: f64 = 0.10;
/// The thrash rule (`mem-guard.sh`'s, 2026-11-11): at or above this percent of `memory.max`, with its `max` count
/// climbing, on under [`THRASH_CPU`] of a core, for [`THRASH_S`] seconds.
pub const THRASH_AT_PCT: u128 = 95;
pub const THRASH_CPU: f64 = 0.02;
pub const THRASH_S: u64 = 300;

impl GuardLimits {
    /// The defaults with WALL_S as the time box.
    pub fn defaults(wall_s: u64) -> GuardLimits {
        GuardLimits {
            stall_s: STALL_S,
            silent_s: SILENT_S,
            wall_s,
            cpu_floor: CPU_FLOOR,
            cpu_s: None,
            cpu_runs: 0,
        }
    }
}

/// One reading of a job: AT (since any epoch, the same for all readings), the log's size, the slice's
/// `cpu.stat usage_usec` and `io.stat` bytes, and the rows parsed so far.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reading {
    pub at: Duration,
    pub log_bytes: u64,
    pub cpu_usec: u64,
    pub io_bytes: u64,
    pub rows: u64,
    /// The signature of the log's last line ([`tail_sig`]); 0: not known (nothing read). A log that grows by the line it
    /// printed before is no new output for the stall rule: a tool that says every minute that its download goes on, with
    /// the same bytes, makes no progress.
    pub last_line_sig: u64,
    /// The slice's `memory.current`, `memory.max` (0: none) and `memory.events` `max` count: the thrash rule's.
    pub mem_current: u64,
    pub mem_max: u64,
    pub max_events: u64,
}

/// The rule that stopped a job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rule {
    Stall,
    Silent,
    Wall,
    Thrash,
    /// The job used more CPU time than its history allows ([`GuardLimits::cpu_s`]).
    Cpu,
}

impl Rule {
    pub fn name(self) -> &'static str {
        match self {
            Rule::Stall => "stall",
            Rule::Silent => "silent",
            Rule::Wall => "wall",
            Rule::Thrash => "thrash",
            Rule::Cpu => "cpu",
        }
    }
}

/// A stop: its rule and how many whole minutes the job went without the progress the rule asks for (for the wall,
/// since its start).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stop {
    pub rule: Rule,
    pub minutes: u64,
    /// A [`Rule::Cpu`] stop's figures; none for the other rules.
    pub cpu: Option<CpuUse>,
}

/// What a [`Rule::Cpu`] stop saw: the CPU seconds the job used since its last row, its limit,
/// and how many runs of its history the limit came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuUse {
    pub used_s: u64,
    pub limit_s: u64,
    pub runs: u32,
}

/// A job's progress so far.
#[derive(Clone, Debug)]
pub struct Tracker {
    start: Duration,
    last: Reading,
    /// The last time the job printed (log bytes or a row).
    output_at: Duration,
    /// The last time it made any progress (output, CPU above the floor, IO).
    active_at: Duration,
    /// Since when the job has been at its cap, reclaiming, on under [`THRASH_CPU`] of a core (none: it is not).
    thrash_since: Option<Duration>,
    /// The share of one core the job used over the last reading's window.
    cpu_share: f64,
    /// The slice's `cpu.stat usage_usec` at the job's last row: the CPU rule reads what the job used since then (it is
    /// armed only from the first row).
    start_cpu: u64,
}

/// What `jobs --once` shows of a job under the guard: how long it has printed nothing, its CPU over the last window as
/// a percent of one core, and the seconds left of its wall.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    pub silent_s: u64,
    pub cpu_pct: u64,
    pub left_s: u64,
}

impl Tracker {
    /// The job's view as of its last reading, under limits L.
    pub fn view(&self, l: &GuardLimits) -> View {
        let now = self.last.at;
        View {
            silent_s: now.saturating_sub(self.output_at).as_secs(),
            cpu_pct: (self.cpu_share * 100.0).round() as u64,
            left_s: l
                .wall_s
                .saturating_sub(now.saturating_sub(self.start).as_secs()),
        }
    }

    /// Whether the job used CPU at or above L's floor over the last reading's window.
    pub fn busy(&self, l: &GuardLimits) -> bool {
        self.cpu_share >= l.cpu_floor
    }

    /// A tracker from the job's first reading.
    pub fn new(start: Reading) -> Tracker {
        Tracker {
            start: start.at,
            last: start,
            output_at: start.at,
            active_at: start.at,
            thrash_since: None,
            cpu_share: 0.0,
            start_cpu: start.cpu_usec,
        }
    }

    /// Takes reading R; the stop when a rule of L is hit.
    pub fn see(&mut self, r: Reading, l: &GuardLimits) -> Option<Stop> {
        let window_usec = r.at.saturating_sub(self.last.at).as_micros() as u64;
        let cpu = r.cpu_usec.saturating_sub(self.last.cpu_usec);
        let output = r.log_bytes > self.last.log_bytes || r.rows > self.last.rows;
        // output that says again what the last window said (the same last line, as far as it is known) tells nothing new:
        // it is no progress for `stall` (a download that hangs and says every minute that it goes on). It still counts
        // for `silent`, which asks only whether the job writes at all, whatever its CPU.
        let repeat = r.rows <= self.last.rows
            && r.last_line_sig != 0
            && r.last_line_sig == self.last.last_line_sig;
        let news = output && !repeat;
        let busy = window_usec > 0 && cpu as f64 >= l.cpu_floor * window_usec as f64;
        self.cpu_share = if window_usec > 0 {
            cpu as f64 / window_usec as f64
        } else {
            0.0
        };
        // at its cap, with the kernel reclaiming to stay under it, IO is refaults: no progress
        let at_cap = r.mem_max > 0
            && u128::from(r.mem_current) * 100 >= u128::from(r.mem_max) * THRASH_AT_PCT;
        let reclaiming = r.max_events > self.last.max_events;
        let io = r.io_bytes > self.last.io_bytes && !at_cap;
        let starved = at_cap
            && reclaiming
            && window_usec > 0
            && (cpu as f64) < THRASH_CPU * window_usec as f64;
        if starved {
            self.thrash_since.get_or_insert(self.last.at);
        } else {
            self.thrash_since = None;
        }
        if output {
            self.output_at = r.at;
        }
        if news || busy || io {
            self.active_at = r.at;
        }
        // a row passed: the report's progress, so the CPU budget counts from here
        if r.rows > self.last.rows {
            self.start_cpu = r.cpu_usec;
        }
        self.last = r;
        let since = |t: Duration| r.at.saturating_sub(t);
        let stop = |rule, s: Duration| {
            Some(Stop {
                rule,
                minutes: s.as_secs() / 60,
                cpu: None,
            })
        };
        let secs = Duration::from_secs;
        if let Some(t) = self.thrash_since
            && since(t) >= secs(THRASH_S)
        {
            return stop(Rule::Thrash, since(t));
        }
        // the CPU the job used since its last row, not the time it took: a loaded machine stretches the wall, never the
        // CPU time; a job whose report passes rows makes progress, whatever CPU its rows take (gates c51-all2/3)
        let used = r.cpu_usec.saturating_sub(self.start_cpu);
        if let Some(limit) = l.cpu_s
            && r.cpu_usec > 0
            && r.rows > 0
            && used >= limit.saturating_mul(1_000_000)
        {
            return Some(Stop {
                rule: Rule::Cpu,
                minutes: since(self.start).as_secs() / 60,
                cpu: Some(CpuUse {
                    used_s: used / 1_000_000,
                    limit_s: limit,
                    runs: l.cpu_runs,
                }),
            });
        }
        if since(self.active_at) >= secs(l.stall_s) {
            return stop(Rule::Stall, since(self.active_at));
        }
        if since(self.output_at) >= secs(l.silent_s) {
            return stop(Rule::Silent, since(self.output_at));
        }
        if since(self.start) >= secs(l.wall_s) {
            return stop(Rule::Wall, since(self.start));
        }
        None
    }
}

/// The wall limit: three times the history's p95, at most the pack's maximum; the pack's maximum without history.
pub fn wall_limit(pack_max_s: u64, p95_s: Option<u64>) -> u64 {
    p95_s.map_or(pack_max_s, |p| pack_max_s.min(p.saturating_mul(3)))
}

/// The verdict's reason for a stop, without the `infra: ` prefix: `stuck (stall)`.
pub fn verdict_text(s: &Stop) -> String {
    match s.rule {
        Rule::Thrash => "thrash".into(),
        r => format!("stuck ({})", r.name()),
    }
}

/// The line appended to the job's log on a stop.
pub fn log_line(s: &Stop) -> String {
    match (s.rule, s.cpu) {
        (Rule::Thrash, _) => format!(
            "=== stopped as thrash ({} min): not a test result",
            s.minutes
        ),
        (Rule::Cpu, Some(c)) => format!(
            "=== stopped as stuck (cpu, {} min): {}: not a test result",
            s.minutes,
            cpu_words(&c)
        ),
        (r, _) => format!(
            "=== stopped as stuck ({}, {} min): not a test result",
            r.name(),
            s.minutes
        ),
    }
}

/// A CPU stop in words: the use since the last row, the limit, and the runs it came from.
fn cpu_words(c: &CpuUse) -> String {
    format!(
        "{} CPU s since its last row, over its limit {} CPU s from {} runs of its history",
        c.used_s, c.limit_s, c.runs
    )
}

/// The first line of the stuck report: what the rule saw.
fn headline(stop: &Stop) -> String {
    match (stop.rule, stop.cpu) {
        (Rule::Cpu, Some(c)) => format!("{}: {}\n", verdict_text(stop), cpu_words(&c)),
        (Rule::Wall, _) => format!(
            "{}: past its wall of {} min\n",
            verdict_text(stop),
            stop.minutes
        ),
        (Rule::Thrash, _) => format!(
            "{}: at its memory cap and reclaiming for {} min\n",
            verdict_text(stop),
            stop.minutes
        ),
        _ => format!(
            "{}: no progress for {} min\n",
            verdict_text(stop),
            stop.minutes
        ),
    }
}

/// The report's file name in the attempt's (or local job's) folder.
pub const STUCK: &str = "stuck.txt";

/// How often a host reads a job: once a minute, or four times within the shortest of L's limits when that is shorter
/// (at least once a second).
pub fn period_s(l: &GuardLimits) -> u64 {
    READ_EVERY_S.min(l.stall_s / 4).min(l.silent_s / 4).max(1)
}

/// How often a host reads a job with the default limits.
pub const READ_EVERY_S: u64 = 60;

/// A reading at AT of the job's SLICE (its cgroup folder) and LOGS, after PREV. A slice that can't be read counts a
/// whole core since PREV and no IO: an unknown is never idle, so such a job can only go silent.
pub fn read(
    b: &saman::Blocking,
    at: Duration,
    slice: Option<&Path>,
    logs: &[PathBuf],
    prev: &Reading,
) -> Reading {
    let log_bytes = logs
        .iter()
        .map(|p| eitri::fs::metadata(b, p).map(|m| m.len()).unwrap_or(0))
        .sum();
    // the last line of each log, read only when the logs grew (a log that did not grow says what it said)
    let last_line_sig = if log_bytes > prev.log_bytes {
        logs.iter()
            .map(|p| tail_sig(&tail_of(b, p)))
            .fold(0u64, u64::wrapping_add)
    } else {
        prev.last_line_sig
    };
    // no cgroups to read without the probe (Android): every slice is one that can't be read
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let stat = slice.map(|p| {
        CgroupStat::read(b, p).map(|s| (s.cpu_usec, s.io_bytes, s.current, s.limit, s.max_events))
    });
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let stat: Option<io::Result<(u64, u64, u64, u64, u64)>> =
        slice.map(|_| Err(io::ErrorKind::Unsupported.into()));
    let (cpu_usec, io_bytes, mem_current, mem_max, max_events) = match stat {
        Some(Ok(s)) => s,
        // no memory reading: never at the cap
        _ => (
            prev.cpu_usec + at.saturating_sub(prev.at).as_micros() as u64,
            prev.io_bytes,
            0,
            0,
            prev.max_events,
        ),
    };
    Reading {
        at,
        log_bytes,
        cpu_usec,
        io_bytes,
        rows: 0,
        last_line_sig,
        mem_current,
        mem_max,
        max_events,
    }
}

/// The bytes of the log at P that its last line is in: its last [`TAIL_BYTES`]; none when it cannot be read.
fn tail_of(b: &saman::Blocking, p: &Path) -> Vec<u8> {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = eitri::fs::open(b, p) else {
        return Vec::new();
    };
    let len = f.metadata().map_or(0, |m| m.len());
    let mut buf = Vec::new();
    if f.seek(SeekFrom::Start(len.saturating_sub(TAIL_BYTES)))
        .is_err()
        || f.take(TAIL_BYTES).read_to_end(&mut buf).is_err()
    {
        return Vec::new();
    }
    buf
}

/// How much of a log's end is read for its last line: a progress line is short.
const TAIL_BYTES: u64 = 4096;

/// The line as the guard compares it: no terminal escapes, no spinner glyph (the braille block a progress bar turns
/// through), and no space at its ends.
pub fn normal_line(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // an escape sequence: `ESC [ … letter`, or `ESC` and one more character
            if chars.next_if_eq(&'[').is_some() {
                for n in chars.by_ref() {
                    if n.is_ascii_alphabetic() || n == '~' {
                        break;
                    }
                }
            } else {
                chars.next();
            }
            continue;
        }
        if ('\u{2800}'..='\u{28ff}').contains(&c) {
            continue;
        }
        out.push(c);
    }
    out.trim().to_string()
}

/// The signature of the last non-empty line of TAIL (a log's last bytes; `\r` and `\n` end a line): never 0 for a line, 0
/// for none. Two readings of a log that print the same line (a progress line said again) have the same signature.
pub fn tail_sig(tail: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let text = String::from_utf8_lossy(tail);
    let Some(line) = text
        .split(['\n', '\r'])
        .map(normal_line)
        .rfind(|l| !l.is_empty())
    else {
        return 0;
    };
    let mut h = std::collections::hash_map::DefaultHasher::new();
    line.hash(&mut h);
    h.finish() | 1
}

/// How long `podman top` may take for one container of the report.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const TOP_LIMIT: Duration = Duration::from_secs(20);

/// Writes [`STUCK`] into DIR for STOP of the job in SLICE (its cgroup folder) with LOG: the rule, the slice's
/// processes (pid, state, CPU seconds, name), `podman top` of each container in it, the log's last 60 lines and the
/// slice's `memory.events`.
pub fn stuck_report(
    b2: &saman::Blocking,
    dir: &Path,
    stop: &Stop,
    slice: Option<&Path>,
    log: &Path,
) -> io::Result<()> {
    let mut t = headline(stop);
    let (mut procs, mut containers) = (vec![], vec![]);
    if let Some(s) = slice {
        walk(b2, s, &mut procs, &mut containers);
    }
    t.push_str("\n== processes (pid state cpu_s name)\n");
    // /proc counts in USER_HZ, 100 on every Linux the runner supports
    let tick = 100.0;
    for pid in &procs {
        let stat = eitri::read_string(
            b2,
            std::path::Path::new(&format!("/proc/{pid}/stat")),
            eitri::SMALL_FILE,
        )
        .unwrap_or_default();
        // `pid (comm) state …`, comm may hold spaces: the fields after its closing parenthesis
        let (name, rest) = match (stat.find('('), stat.rfind(')')) {
            (Some(a), Some(b)) if a < b => (&stat[a + 1..b], &stat[b + 1..]),
            _ => ("?", ""),
        };
        let f: Vec<&str> = rest.split_whitespace().collect();
        let ticks = |i: usize| f.get(i).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        let cpu = (ticks(11) + ticks(12)) as f64 / tick;
        let state = f.first().copied().unwrap_or("?");
        t.push_str(&format!("{pid} {state} {cpu:.1} {name}\n"));
    }
    t.push_str("\n== containers\n");
    if containers.is_empty() {
        t.push_str("none\n");
    }
    for c in &containers {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let top = super::run::limited(
            b2,
            Path::new("podman"),
            &["top", c.as_str()],
            &[],
            TOP_LIMIT,
        )
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_else(|e| format!("({e})\n"));
        // no podman to ask where jobs never run (Android)
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let top = String::from("(no podman here)\n");
        t.push_str(&format!("-- {c}\n{top}"));
    }
    t.push_str("\n== log (last 60 lines)\n");
    let text = eitri::fs::read(b2, log).unwrap_or_default();
    let text = String::from_utf8_lossy(&text);
    let lines: Vec<&str> = text.lines().collect();
    for l in &lines[lines.len().saturating_sub(60)..] {
        t.push_str(l);
        t.push('\n');
    }
    t.push_str("\n== memory.events\n");
    if let Some(s) = slice {
        t.push_str(
            &eitri::read_string(
                b2,
                std::path::Path::new(&s.join("memory.events")),
                eitri::SMALL_FILE,
            )
            .unwrap_or_default(),
        );
    }
    eitri::replace_file(
        b2,
        std::path::Path::new(&dir.join(STUCK)),
        AsRef::<[u8]>::as_ref(&t),
    )
    .map_err(io::Error::from)
}

/// The pids under cgroup DIR, and the containers (podman's `libpod-<id>.scope`).
fn walk(b: &saman::Blocking, dir: &Path, procs: &mut Vec<u32>, containers: &mut Vec<String>) {
    if let Ok(t) = eitri::read_string(
        b,
        std::path::Path::new(&dir.join("cgroup.procs")),
        eitri::SMALL_FILE,
    ) {
        procs.extend(t.lines().filter_map(|l| l.trim().parse::<u32>().ok()));
    }
    let Ok(entries) = eitri::fs::read_dir(b, dir) else {
        return;
    };
    let mut subs: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect();
    subs.sort();
    for s in subs {
        if let Some(id) = s
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_prefix("libpod-")?.strip_suffix(".scope"))
            .filter(|id| !id.starts_with("conmon"))
        {
            containers.push(id.to_string());
        }
        walk(b, &s, procs, containers);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use forseti::Verdict;
    use forseti::classify::{ExitEvidence, classify};

    /// Short limits, as the host rows pass them: stall 20 min, silent 45 min, wall 2 h.
    fn limits() -> GuardLimits {
        GuardLimits::defaults(2 * 3600)
    }

    /// Readings once a minute for MINUTES, each from STEP (the change over the minute); the first stop and its
    /// minute.
    fn run(minutes: u64, step: impl Fn(u64) -> Reading) -> Option<(u64, Stop)> {
        let mut now = Reading::default();
        let mut t = Tracker::new(now);
        for m in 1..=minutes {
            let d = step(m);
            now = Reading {
                at: Duration::from_secs(m * 60),
                log_bytes: now.log_bytes + d.log_bytes,
                cpu_usec: now.cpu_usec + d.cpu_usec,
                io_bytes: now.io_bytes + d.io_bytes,
                rows: now.rows + d.rows,
                // the last line's signature is a level too
                last_line_sig: d.last_line_sig,
                // the memory is a level, the `max` events a count
                mem_current: d.mem_current,
                mem_max: d.mem_max,
                max_events: now.max_events + d.max_events,
            };
            if let Some(s) = t.see(now, &limits()) {
                return Some((m, s));
            }
        }
        None
    }

    const MINUTE_USEC: u64 = 60_000_000;

    /// [D] (Task 33) the guard's view of a job: the time since it printed, its CPU over the last window and the wall
    /// left
    #[test]
    fn the_view_shows_silence_cpu_and_the_wall_left() {
        let l = limits();
        let mut t = Tracker::new(Reading::default());
        let minute = |m: u64, log: u64, cpu: u64| Reading {
            at: Duration::from_secs(m * 60),
            log_bytes: log,
            cpu_usec: cpu,
            ..Reading::default()
        };
        // printed in minute 1, then nothing for 3 minutes, on a quarter of a core in the last one
        assert!(t.see(minute(1, 10, MINUTE_USEC), &l).is_none());
        assert!(t.see(minute(2, 10, 2 * MINUTE_USEC), &l).is_none());
        assert!(t.see(minute(3, 10, 3 * MINUTE_USEC), &l).is_none());
        assert!(
            t.see(minute(4, 10, 3 * MINUTE_USEC + MINUTE_USEC / 4), &l)
                .is_none()
        );
        assert_eq!(
            t.view(&l),
            View {
                silent_s: 3 * 60,
                cpu_pct: 25,
                left_s: 2 * 3600 - 4 * 60,
            }
        );
    }

    /// [D] (the proof run 10f: `rustup toolchain install` hung 20 min on a download that stood still, and `mise` said so
    /// every minute with the same bytes) A job whose log grows every minute by the same last line, with no CPU and no
    /// IO, is stalled at the stall limit: the repeated line is not progress. A line that changes (its bytes moved) is.
    #[test]
    fn a_log_that_repeats_its_progress_line_with_no_change_stalls_the_job() {
        let said = tail_sig(b"mise rustup@1.100.0 downloading (128 KB of 40 MB)\n");
        let repeating = |_| Reading {
            log_bytes: 60,
            last_line_sig: said,
            ..Reading::default()
        };
        // the line is new in minute 1 (it was not known before); from minute 2 it only repeats: 20 minutes on, minute 21
        let stop = run(120, repeating);
        assert_eq!(
            stop,
            Some((
                21,
                Stop {
                    rule: Rule::Stall,
                    minutes: 20,
                    cpu: None,
                }
            ))
        );
        // the same job, its line moving each minute (the bytes it downloaded): no stop in 40 minutes
        let moving = |m| Reading {
            log_bytes: 60,
            last_line_sig: tail_sig(format!("downloading ({m} KB of 40 MB)\n").as_bytes()),
            ..Reading::default()
        };
        assert_eq!(run(40, moving), None);
        // and one whose last line is not known (nothing was read) counts its growth as it did
        let unknown = |_| Reading {
            log_bytes: 60,
            ..Reading::default()
        };
        assert_eq!(run(40, unknown), None);
        // CPU still counts as progress under a repeating line
        let busy = |_| Reading {
            cpu_usec: MINUTE_USEC,
            ..repeating(0)
        };
        assert_eq!(run(30, busy), None);
    }

    /// [D] A repeated line is no news for `stall` and the line is the same through a spinner glyph, a terminal escape and
    /// a trailing space; a different line, or none, is not the same.
    #[test]
    fn the_last_line_is_compared_without_its_spinner_and_escapes() {
        let a = tail_sig("\u{1b}[2K\u{283b} rustup 1.100.0  128 KB\r".as_bytes());
        let b = tail_sig("old line\n\u{283d} rustup 1.100.0  128 KB \n\n".as_bytes());
        assert_ne!(a, 0);
        assert_eq!(a, b);
        assert_ne!(a, tail_sig(b"rustup 1.100.0  129 KB\n"));
        assert_eq!(tail_sig(b""), 0);
        assert_eq!(tail_sig(b"\n  \n"), 0);
        // the stop's text is the one the classifier and the store name
        assert_eq!(
            verdict_text(&Stop {
                rule: Rule::Stall,
                minutes: 20,
                cpu: None,
            }),
            forseti::classify::infra::STUCK_STALL
        );
    }

    /// [D] A busy loop that prints nothing (a livelock) is never stalled — it uses a whole core — but it stops at
    /// silent, 45 min after its last output.
    #[test]
    fn silent_but_busy_stops_at_silent() {
        let busy = |_| Reading {
            cpu_usec: MINUTE_USEC,
            ..Reading::default()
        };
        let stop = run(120, busy);
        assert_eq!(
            stop,
            Some((
                45,
                Stop {
                    rule: Rule::Silent,
                    minutes: 45,
                    cpu: None,
                }
            ))
        );
        // its output before the loop counts from then
        let stop = run(120, |m| Reading {
            log_bytes: u64::from(m <= 10) * 100,
            ..busy(m)
        });
        assert_eq!(stop.map(|(m, s)| (m, s.rule)), Some((55, Rule::Silent)));
    }

    /// [D] `sleep 600`: no output, no CPU, no IO stops at stall after 20 min; CPU under the floor (an idle VM's 5 %)
    /// is no progress.
    #[test]
    fn idle_sleep_stops_at_stall() {
        let stop = run(120, |_| Reading::default());
        assert_eq!(
            stop,
            Some((
                20,
                Stop {
                    rule: Rule::Stall,
                    minutes: 20,
                    cpu: None,
                }
            ))
        );
        let idle_vm = |_| Reading {
            cpu_usec: MINUTE_USEC / 20,
            ..Reading::default()
        };
        assert_eq!(
            run(120, idle_vm).map(|(m, s)| (m, s.rule)),
            Some((20, Rule::Stall))
        );
        // at the floor it is busy
        let at_floor = |_| Reading {
            cpu_usec: MINUTE_USEC / 10,
            ..Reading::default()
        };
        assert_eq!(
            run(120, at_floor).map(|(m, s)| (m, s.rule)),
            Some((45, Rule::Silent))
        );
    }

    /// [D] A slow job that prints a line every few minutes and does little else is never stopped before its wall;
    /// a parsed row is output too.
    #[test]
    fn slow_but_printing_never_stops() {
        let slow = |m: u64| Reading {
            log_bytes: u64::from(m.is_multiple_of(15)) * 2,
            ..Reading::default()
        };
        assert_eq!(run(119, slow), None);
        let rows = |m: u64| Reading {
            rows: u64::from(m.is_multiple_of(15)),
            ..Reading::default()
        };
        assert_eq!(run(119, rows), None);
        // the wall still ends it
        assert_eq!(
            run(180, slow),
            Some((
                120,
                Stop {
                    rule: Rule::Wall,
                    minutes: 120,
                    cpu: None,
                }
            ))
        );
    }

    /// [D] IO alone (a build writing to a file) keeps a job from stalling, but not from going silent.
    #[test]
    fn io_alone_is_progress_for_stall_but_not_for_silent() {
        let io = |_| Reading {
            io_bytes: 4096,
            ..Reading::default()
        };
        assert_eq!(
            run(120, io).map(|(m, s)| (m, s.rule)),
            Some((45, Rule::Silent))
        );
        // IO that stops: stall 20 min after the last write
        let io_then_idle = |m: u64| Reading {
            io_bytes: u64::from(m <= 30) * 4096,
            ..Reading::default()
        };
        assert_eq!(
            run(120, io_then_idle),
            Some((
                45,
                Stop {
                    rule: Rule::Silent,
                    minutes: 45,
                    cpu: None,
                }
            ))
        );
        let io_then_idle = |m: u64| Reading {
            io_bytes: u64::from(m <= 10) * 4096,
            ..Reading::default()
        };
        assert_eq!(
            run(120, io_then_idle),
            Some((
                30,
                Stop {
                    rule: Rule::Stall,
                    minutes: 20,
                    cpu: None,
                }
            ))
        );
    }

    /// [D] pure: a host reads between whole seconds (the hub's rows read every second, stall 2 s): output seen at
    /// 4.99 s and none at 6.0 s is 1.01 s without output, not 2; at 6.99 s it is 2
    #[test]
    fn a_reading_counts_the_fraction_of_its_second() {
        let l = GuardLimits {
            stall_s: 2,
            silent_s: 4,
            ..limits()
        };
        let at = |ms| Reading {
            at: Duration::from_millis(ms),
            log_bytes: 1,
            ..Reading::default()
        };
        let mut t = Tracker::new(Reading::default());
        assert_eq!(t.see(at(4990), &l), None);
        assert_eq!(t.see(at(6000), &l), None, "1.01 s without output");
        assert_eq!(t.see(at(6990), &l).map(|s| s.rule), Some(Rule::Stall));
    }

    /// [D] pure (proof run 9: an xtask job was stopped "past its 255 s time box", 3 times the quiet runs' wall, on a
    /// loaded laptop): under a CPU limit a job that is slow on a loaded machine but has used little CPU is not stopped, a
    /// job that spins past the limit is, and a host that reads no CPU time (`cpu_usec` stays 0: macOS) never stops one by
    /// this rule.
    #[test]
    fn the_cpu_rule_stops_a_spinner_and_never_a_slow_job() {
        let l = GuardLimits {
            cpu_s: Some(300),
            ..GuardLimits::defaults(3600)
        };
        let run_with = |cpu_per_minute: u64, minutes: u64| {
            // past its first row at the start, so the rule is armed
            let mut t = Tracker::new(Reading {
                rows: 1,
                ..Reading::default()
            });
            for m in 1..=minutes {
                let r = Reading {
                    at: Duration::from_secs(m * 60),
                    // output every minute: the stall and silent rules stay out of it
                    log_bytes: m,
                    cpu_usec: m * cpu_per_minute,
                    rows: 1,
                    ..Reading::default()
                };
                if let Some(s) = t.see(r, &l) {
                    return Some((m, s.rule));
                }
            }
            None
        };
        // a loaded machine: 20 minutes at a tenth of a core is 120 CPU seconds, under 300
        assert_eq!(run_with(MINUTE_USEC / 10, 20), None, "slow, not stuck");
        // a spinner: a whole core passes 300 CPU seconds in the fifth minute
        assert_eq!(run_with(MINUTE_USEC, 10), Some((5, Rule::Cpu)));
        // no CPU time read: no stop by this rule
        assert_eq!(run_with(0, 59), None, "a host that reads none");
        assert_eq!(
            verdict_text(&Stop {
                rule: Rule::Cpu,
                minutes: 5,
                cpu: None,
            }),
            "stuck (cpu)"
        );
    }

    /// [D] pure (gates c51-all2 and c51-all3: a conformance shard that passed a row every few seconds was stopped as
    /// `stuck (cpu)` at 3 min, its hubs' CPU over a history limit): a job whose report passes rows makes progress, so
    /// the CPU budget counts from its last row; a job that passes no more rows and spins is still stopped, with its use,
    /// its limit and the runs the limit came from in the stop.
    #[test]
    fn a_job_that_passes_rows_spends_its_cpu_budget_per_row() {
        let l = GuardLimits {
            cpu_s: Some(100),
            cpu_runs: 12,
            ..GuardLimits::defaults(3600)
        };
        let mut t = Tracker::new(Reading::default());
        let at = |m: u64, rows: u64| Reading {
            at: Duration::from_secs(m * 60),
            log_bytes: m,
            // a whole core and a half: 90 CPU seconds a minute
            cpu_usec: m * MINUTE_USEC * 3 / 2,
            rows,
            ..Reading::default()
        };
        // a row each minute: 10 minutes, 900 CPU seconds, never 100 since a row
        for m in 1..=10 {
            assert_eq!(t.see(at(m, m), &l), None, "minute {m}: a row passed");
        }
        // no row in minute 11: 90 since the last; in minute 12: 180, over 100
        assert_eq!(t.see(at(11, 10), &l), None);
        let s = t
            .see(at(12, 10), &l)
            .expect("a spinner with no row is stopped");
        assert_eq!(s.rule, Rule::Cpu);
        assert_eq!(
            s.cpu,
            Some(CpuUse {
                used_s: 180,
                limit_s: 100,
                runs: 12
            })
        );
        let line = log_line(&s);
        assert!(
            line.contains("180 CPU s since its last row")
                && line.contains("its limit 100 CPU s")
                && line.contains("12 runs"),
            "{line}"
        );
    }

    /// [D] pure (gate c52-sm, 2026-12-22: three conformance shards stopped as stuck (cpu) before their first row, their
    /// cargo build colder than its history): the stretch before a job's first row (its build) is no work comparable
    /// across runs, so the CPU rule is armed only from the first row; before it the stall and silent rules guard the
    /// build. From the first row the budget counts per row, as before.
    #[test]
    fn the_cpu_rule_is_armed_only_from_the_first_row() {
        let l = GuardLimits {
            cpu_s: Some(100),
            cpu_runs: 12,
            ..GuardLimits::defaults(3600)
        };
        let mut t = Tracker::new(Reading::default());
        let at = |m: u64, rows: u64| Reading {
            at: Duration::from_secs(m * 60),
            log_bytes: m,
            cpu_usec: m * MINUTE_USEC * 3 / 2,
            rows,
            ..Reading::default()
        };
        // the build: 10 minutes at a core and a half (900 CPU s), new lines each minute, no row
        for m in 1..=10 {
            assert_eq!(
                t.see(at(m, 0), &l),
                None,
                "minute {m}: the build, before any row"
            );
        }
        // the first row: the budget counts from it
        assert_eq!(t.see(at(11, 1), &l), None);
        assert_eq!(t.see(at(12, 1), &l), None, "90 CPU s since the row");
        let s = t
            .see(at(13, 1), &l)
            .expect("a spinner after its first row is stopped");
        assert_eq!(s.rule, Rule::Cpu);
        assert_eq!(s.cpu.map(|c| c.used_s), Some(180));
    }

    /// [D] With history the wall is three p95s, at most the pack's maximum; without, the pack's.
    #[test]
    fn wall_is_three_p95_capped_by_the_pack() {
        assert_eq!(wall_limit(5400, Some(600)), 1800);
        assert_eq!(wall_limit(5400, Some(3600)), 5400);
        assert_eq!(wall_limit(5400, None), 5400);
        assert_eq!(wall_limit(9000, Some(0)), 0);
    }

    /// [D] The hosts read once a minute, or four times within the shortest limit when that is shorter (the host rows'
    /// short limits); a reading takes the slice's CPU and IO and the logs' sizes; a slice that can't be read counts as
    /// a busy core (an unknown is never idle), so it can only go silent.
    #[test]
    fn a_host_reads_the_slice_and_its_logs() {
        saman::entry(|b2| {
            assert_eq!(period_s(&limits()), 60);
            let short = GuardLimits {
                stall_s: 20,
                silent_s: 40,
                ..limits()
            };
            assert_eq!(period_s(&short), 5);
            let tiny = GuardLimits {
                stall_s: 2,
                silent_s: 4,
                ..limits()
            };
            assert_eq!(period_s(&tiny), 1);

            let d = tempfile::tempdir().unwrap();
            let slice = d.path().join("slice");
            eitri::fs::create_dir_all(b2, &slice).unwrap();
            for (f, s) in [
                ("memory.current", "1048576\n"),
                ("memory.max", "2097152\n"),
                ("memory.events", "low 0\nhigh 0\nmax 7\noom 0\noom_kill 0\n"),
                ("cpu.stat", "usage_usec 5000000\n"),
                (
                    "io.stat",
                    "8:0 rbytes=10 wbytes=20 rios=1 wios=1 dbytes=0 dios=0\n",
                ),
            ] {
                eitri::replace_file(
                    b2,
                    std::path::Path::new(&slice.join(f)),
                    AsRef::<[u8]>::as_ref(&s),
                )
                .unwrap();
            }
            let (a, b) = (d.path().join("a.log"), d.path().join("b.log"));
            eitri::replace_file(b2, std::path::Path::new(&a), "12345".as_bytes()).unwrap();
            eitri::replace_file(b2, std::path::Path::new(&b), "678".as_bytes()).unwrap();
            let prev = Reading {
                at: Duration::from_secs(60),
                cpu_usec: 1,
                ..Reading::default()
            };
            let logs = [a, b, d.path().join("none.log")];
            let r = read(b2, Duration::from_secs(120), Some(&slice), &logs, &prev);
            assert_eq!(
                r,
                Reading {
                    at: Duration::from_secs(120),
                    log_bytes: 8,
                    cpu_usec: 5_000_000,
                    io_bytes: 30,
                    rows: 0,
                    // each log's last line, the logs having grown
                    last_line_sig: tail_sig(b"12345").wrapping_add(tail_sig(b"678")),
                    mem_current: 1_048_576,
                    mem_max: 2_097_152,
                    max_events: 7,
                }
            );
            let unread = read(
                b2,
                Duration::from_secs(120),
                Some(&d.path().join("gone")),
                &logs,
                &prev,
            );
            assert_eq!((unread.cpu_usec, unread.io_bytes), (60_000_001, 0));
            assert_eq!(
                read(b2, Duration::from_secs(120), None, &logs, &prev).cpu_usec,
                60_000_001
            );
        })
        .unwrap();
    }

    /// [D] `stuck.txt`: the rule, the slice's processes with their state and CPU, each container's `podman top`, the
    /// log's last 60 lines and the slice's `memory.events`.
    #[test]
    fn a_stuck_report_has_its_sections() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let slice = d.path().join("slice");
            let svc = slice.join("job.service");
            eitri::fs::create_dir_all(b, &svc).unwrap();
            eitri::replace_file(
                b,
                std::path::Path::new(&svc.join("cgroup.procs")),
                format!("{}\n", std::process::id()).as_bytes(),
            )
            .unwrap();
            eitri::replace_file(
                b,
                std::path::Path::new(&slice.join("memory.events")),
                "oom 0\noom_kill 0\n".as_bytes(),
            )
            .unwrap();
            let log = d.path().join("job.log");
            let lines: String = (1..=100).map(|i| format!("line {i}\n")).collect();
            eitri::replace_file(b, std::path::Path::new(&log), AsRef::<[u8]>::as_ref(&lines))
                .unwrap();
            let stop = Stop {
                rule: Rule::Stall,
                minutes: 20,
                cpu: None,
            };
            stuck_report(b, d.path(), &stop, Some(&slice), &log).unwrap();
            let t = eitri::read_string(
                b,
                std::path::Path::new(&d.path().join(STUCK)),
                eitri::SMALL_FILE,
            )
            .unwrap();
            assert!(
                t.starts_with("stuck (stall): no progress for 20 min\n"),
                "{t}"
            );
            let me = format!("\n{} ", std::process::id());
            let procs = t.split("== processes").nth(1).unwrap();
            assert!(procs.contains(&me), "{t}");
            assert!(t.contains("== containers\nnone\n"), "{t}");
            let tail = t.split("== log (last 60 lines)\n").nth(1).unwrap();
            assert!(
                tail.starts_with("line 41\n") && tail.contains("line 100\n"),
                "{t}"
            );
            assert!(!tail.contains("line 40\n"));
            assert!(t.contains("== memory.events\noom 0\noom_kill 0\n"), "{t}");
        })
        .unwrap();
    }

    /// A job at its cap: 99 % of a 1 GiB `memory.max`, the `max` count climbing, CPU at CPU_PCT of a core (percent).
    fn at_cap(cpu_pct: u64) -> impl Fn(u64) -> Reading {
        move |_| Reading {
            cpu_usec: MINUTE_USEC / 100 * cpu_pct,
            mem_current: (1 << 30) / 100 * 99,
            mem_max: 1 << 30,
            max_events: 50,
            ..Reading::default()
        }
    }

    /// [D] A job at its cap, its `max` count climbing, on under 2 % of a core, stops as thrash after 300 s: its
    /// refaults write no log and move IO, which at the cap counts for nothing.
    #[test]
    fn a_job_at_its_cap_without_progress_ends_as_thrash() {
        let thrash = |m| Reading {
            io_bytes: 1 << 20,
            ..at_cap(1)(m)
        };
        assert_eq!(
            run(120, thrash),
            Some((
                5,
                Stop {
                    rule: Rule::Thrash,
                    minutes: 5,
                    cpu: None,
                }
            ))
        );
        // below the cap, or with the count still, it is only idle: stall
        let below = |m| Reading {
            mem_current: 1 << 29,
            ..at_cap(1)(m)
        };
        assert_eq!(run(120, below).map(|(_, s)| s.rule), Some(Rule::Stall));
        let still = |m| Reading {
            max_events: 0,
            ..at_cap(1)(m)
        };
        assert_eq!(run(120, still).map(|(_, s)| s.rule), Some(Rule::Stall));
        // no limit is never a cap
        let unlimited = |m| Reading {
            mem_max: 0,
            ..at_cap(1)(m)
        };
        assert_eq!(run(120, unlimited).map(|(_, s)| s.rule), Some(Rule::Stall));
    }

    /// [D] CPU progress (2 % of a core or more) restarts the 300 s window: a job that works a minute in every four
    /// is not thrashing; four idle minutes and then work is not either.
    #[test]
    fn the_thrash_window_resets_on_cpu_progress() {
        let works_now_and_then = |m: u64| at_cap(if m.is_multiple_of(4) { 50 } else { 1 })(m);
        assert_eq!(
            run(14, works_now_and_then),
            None,
            "a minute of work in every four never fills the window"
        );
        // a window of four calm minutes then work, then the window runs again from there
        let after = |m: u64| at_cap(if m == 4 { 50 } else { 1 })(m);
        assert_eq!(
            run(120, after).map(|(m, s)| (m, s.rule)),
            Some((9, Rule::Thrash))
        );
    }

    /// [D] While a job is at its cap IO is no progress, so refaults can't keep it alive; off the cap IO still is.
    #[test]
    fn io_at_the_cap_is_not_progress() {
        let io = |m| Reading {
            io_bytes: 4096,
            ..at_cap(1)(m)
        };
        assert_eq!(run(120, io).map(|(_, s)| s.rule), Some(Rule::Thrash));
        let off_cap = |_| Reading {
            io_bytes: 4096,
            ..Reading::default()
        };
        assert_eq!(run(120, off_cap).map(|(_, s)| s.rule), Some(Rule::Silent));
    }

    /// [D] A stop's verdict is `infra: stuck (<rule>)` (`infra: thrash` for the thrash rule) through
    /// `forseti::classify`, whatever the exit (the kill's SIGKILL, a timeout): never red, never a timeout; the log
    /// line says so.
    #[test]
    fn the_verdict_is_infra_never_red() {
        let s = Stop {
            rule: Rule::Thrash,
            minutes: 5,
            cpu: None,
        };
        assert_eq!(verdict_text(&s), "thrash");
        assert_eq!(
            log_line(&s),
            "=== stopped as thrash (5 min): not a test result"
        );
        let ev = ExitEvidence {
            kill_reason: Some(format!("infra: {}", verdict_text(&s))),
            exit_code: Some(137),
            ..ExitEvidence::default()
        };
        assert_eq!(classify(&ev), Verdict::Infra("thrash".into()));
        for rule in [Rule::Stall, Rule::Silent, Rule::Wall] {
            let s = Stop {
                rule,
                minutes: 20,
                cpu: None,
            };
            let ev = ExitEvidence {
                kill_reason: Some(format!("infra: {}", verdict_text(&s))),
                exit_code: Some(137),
                timed_out: rule == Rule::Wall,
                ..ExitEvidence::default()
            };
            assert_eq!(
                classify(&ev),
                Verdict::Infra(format!("stuck ({})", rule.name()))
            );
        }
        let s = Stop {
            rule: Rule::Stall,
            minutes: 20,
            cpu: None,
        };
        assert_eq!(verdict_text(&s), "stuck (stall)");
        assert_eq!(
            log_line(&s),
            "=== stopped as stuck (stall, 20 min): not a test result"
        );
    }
}
