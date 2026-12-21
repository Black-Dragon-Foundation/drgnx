//! The stall judge: from what a look of the watchdog read, which kind of late a late runtime is.
//!
//! A runtime is late when a canary task of its workers has not ticked in time. Lateness alone says nothing about who
//! made it. The judge reads the evidence of the late time and says one of four things:
//!
//! - [`Verdict::Quiet`]: not late, and nothing held.
//! - [`Verdict::Held`]: the hub's own code held a worker. A named poll in progress past the threshold, a blocking job past
//!   it, or (no named poll) a worker that ran on the CPU, or sat in a wait inside a file system, for half the lateness or
//!   more while the machine shows no load. This is a stall and fails a test. The wait of a thread in the disk's wait is
//!   one rule ([`DiskWait`]) for a held poll and for a worker of the evidence alike. A worker asleep in the disk's wait
//!   inside a
//!   file call (`openat`, `read`, …: `/proc/<pid>/task/<tid>/syscall`) is the hub's own file call made on a worker: held
//!   and named, whatever the load of the disk. The same sleep in no call at all is a page fault: the machine's
//!   ([`Verdict::Late`]) when the page of the worker's program counter is not mapped (it waits to run code it has not run:
//!   the page of its own code, in the hub's binary or a library), whatever the hub maps; else only when the program counter
//!   is in the hub's binary or a library and the process maps no data file. A data file the hub maps (a store, an index) is
//!   read by the hub's own code, so a wait of a worker that runs is held, naming the files.
//! - [`Verdict::Late`]: the machine made the lateness: a worker waited on a run queue for half of it, the container was
//!   throttled, or the pressure of the CPU or the disk is over its bound, or every held worker sleeps in the disk's wait
//!   (or waits on a futex while another held worker sleeps in it: the lock's holder waits for the disk) with the disk
//!   loaded. Also the evidence that cannot be read
//!   ([`Evidence::Unavailable`]): not proven, so it is a warning, never a fail. Recorded, never a stall.
//! - [`Verdict::Unexplained`]: late with no named poll, no machine cause and no worker on the CPU: a runtime that stopped
//!   for nothing the evidence shows. A test fails on it; the hub warns and logs its evidence.
//!
//! The judge is pure: the inputs are values ([`Look`]), so each case is a test with no clock and no load. The readers
//! ([`Evidence`]'s sources in `stall.rs`) are the only code that reads the kernel; each reader's parsing is a pure function
//! here, with its fixture in the tests.

use std::time::Duration;

/// The CPU pressure (`some avg10`, the percent of the last 10 s in which a task waited for a CPU) at which a lateness is
/// the machine's: a fifth of the time is a machine that does not run what it is asked to.
pub const PSI_CPU_BOUND: f64 = 20.0;

/// The disk pressure (`some avg10` of `io.pressure`) at which a wait for the disk is the machine's: a tenth of the time
/// spent waiting for the disk is a loaded disk, the hub's call is not the cause.
pub const PSI_IO_BOUND: f64 = 10.0;

/// The throttled time of the container (`throttled_usec` of `cpu.stat`, the delta over the lateness) at which a lateness is
/// the machine's: any throttle at all (greater than this), since a throttled container ran nothing for that time and
/// `schedstat` does not show it.
pub const THROTTLE_BOUND: Duration = Duration::ZERO;

/// Where a pressure was read: the hub's own cgroup, or the host (in a container `/proc/pressure` is the host's).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PressureFrom {
    Cgroup,
    Host,
}

/// The pressure of the CPU and of the disk: `some avg10`, in percent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pressure {
    pub cpu: f64,
    pub io: f64,
    /// How long some task of the hub's cgroup waited for the disk over the lateness (the growth of `io.pressure`'s
    /// `some total=`): the evidence of one short stall, which the ten-second mean `io` cannot show. Zero when the
    /// counter is not read (the host's files, another OS).
    pub io_stalled: Duration,
    pub from: PressureFrom,
}

/// One worker over the lateness: how long it ran on the CPU and how long it waited on a run queue (the deltas since the
/// look at the start of the lateness), and what it does now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worker {
    pub thread: String,
    pub tid: i64,
    pub state: String,
    pub wchan: String,
    pub on_cpu: Duration,
    pub run_wait: Duration,
    /// Where the worker is in the kernel now ([`super::Syscall`]), the program counter of a worker blocked in no call, and
    /// whether the page of it is mapped: what [`HeldPoll`] holds for a held poll. None where the kernel does not say.
    pub call: Option<super::Syscall>,
    pub pc: Option<u64>,
    pub pc_present: Option<bool>,
}

impl Worker {
    /// Whether the worker waits now inside a file system or for a page or a block (`is_disk_wait`).
    pub fn in_fs_wait(&self) -> bool {
        super::is_disk_wait(&self.state, &self.wchan)
    }
}

/// What the readers found for the lateness.
#[derive(Clone, Debug, PartialEq)]
pub enum Evidence {
    /// Nothing could be read (an OS without a reader, or a kernel that gives none of the files).
    Unavailable,
    Read {
        workers: Vec<Worker>,
        /// The throttled time over the lateness; none: the OS has no throttle, or the file is not there.
        throttled: Option<Duration>,
        pressure: Option<Pressure>,
    },
}

/// A poll of a named task, or a blocking job, in progress past the threshold.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldPoll {
    pub thread: String,
    pub task: String,
    pub ms: u128,
    /// The kernel's state and wait channel of the thread; none for a blocking job, and off Linux.
    pub wait: Option<(String, String)>,
    /// The system call the thread is in ([`super::Syscall`]); none for a blocking job, off Linux, or when the kernel does not
    /// say.
    pub call: Option<super::Syscall>,
    /// The program counter of a thread blocked in no call; none otherwise.
    pub pc: Option<u64>,
    /// Whether the page of `pc` is mapped in the process now (`/proc/self/pagemap`, bit 63): a thread that waits for the
    /// page it executes in has none; one that executes and waits for a page of data has it. None when it cannot be read.
    pub pc_present: Option<bool>,
}

impl HeldPoll {
    /// Whether the thread sleeps in the disk's wait.
    fn in_disk_sleep(&self) -> bool {
        self.wait
            .as_ref()
            .is_some_and(|(s, _)| s.trim_start().starts_with('D'))
    }

    /// Whether the thread waits on a futex (a lock or a condition variable): its wait channel starts with `futex`.
    fn in_futex_wait(&self) -> bool {
        self.wait
            .as_ref()
            .is_some_and(|(_, wchan)| wchan.starts_with("futex"))
    }

    /// The file call the thread sleeps in, when it sleeps in the disk's wait inside one: the hub's own call, made on a
    /// thread that runs tasks.
    fn file_call(&self) -> Option<&'static str> {
        match self.call {
            Some(super::Syscall::In(nr)) if self.in_disk_sleep() => super::file_call(nr),
            _ => None,
        }
    }

    /// Whether the thread sleeps in the disk's wait in no call at all: a page of a mapped file (the hub's own binary, a
    /// map) is read from the disk, which no call of the hub's made.
    fn in_page_wait(&self) -> bool {
        self.in_disk_sleep() && self.call == Some(super::Syscall::Outside)
    }
}

/// Everything one verdict reads.
#[derive(Debug)]
pub struct Look<'a> {
    /// How late the latest canary is.
    pub late: Duration,
    /// The threshold: a lateness or a poll over it is looked at.
    pub threshold: Duration,
    /// The polls and blocking jobs in progress past the threshold.
    pub held: &'a [HeldPoll],
    pub evidence: Evidence,
    /// The process's mappings now; none when they cannot be read (a page wait is then never excused).
    pub maps: Option<&'a [super::Mapping]>,
}

/// The judge's word.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    Quiet,
    /// A stall: one line for each held thread, or the unnamed hold.
    Held(Vec<String>),
    /// Late, and the machine's (or not proven): the line says why.
    Late(String),
    /// Late for nothing the evidence shows: the line has the evidence.
    Unexplained(String),
}

impl Verdict {
    /// Whether the verdict is the hub's own code (a stall): a test fails on it, and the control plane judges it.
    pub fn is_held(&self) -> bool {
        matches!(self, Verdict::Held(_))
    }

    /// Whether a test fails on it: a hold, or a lateness no machine cause explains.
    pub fn fails_a_test(&self) -> bool {
        matches!(self, Verdict::Held(_) | Verdict::Unexplained(_))
    }
}

/// What a verdict means for the one episode of late the check is in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Nothing,
    /// The machine's lateness (or not proven), told once for the episode.
    Late(String),
    /// A stall: two failing looks in a row. UNEXPLAINED: no hold was named, and nothing of the machine explains it.
    Stall {
        unexplained: bool,
        line: String,
    },
    /// The stall ended.
    Ended,
}

/// The episode of late the check is in: the one place that counts looks (one late look is a thread that was not
/// scheduled; a stall is two failing looks in a row) and tells each machine cause once.
#[derive(Debug, Default)]
pub struct Episode {
    fails: u32,
    late_told: bool,
    stalled: bool,
}

impl Episode {
    /// The look's verdict V moves the episode; the event is what the check tells.
    pub fn step(&mut self, v: &Verdict) -> Event {
        match v {
            Verdict::Quiet => {
                let was = self.stalled;
                *self = Episode::default();
                if was { Event::Ended } else { Event::Nothing }
            }
            Verdict::Late(line) => {
                self.fails = 0;
                if self.stalled {
                    self.stalled = false;
                    return Event::Ended;
                }
                if self.late_told {
                    Event::Nothing
                } else {
                    self.late_told = true;
                    Event::Late(line.clone())
                }
            }
            Verdict::Held(lines) => self.fail(false, lines.join("; ")),
            Verdict::Unexplained(line) => self.fail(true, line.clone()),
        }
    }

    fn fail(&mut self, unexplained: bool, line: String) -> Event {
        self.fails += 1;
        if self.fails >= 2 && !self.stalled {
            self.stalled = true;
            return Event::Stall { unexplained, line };
        }
        Event::Nothing
    }
}

fn ms(d: Duration) -> u128 {
    d.as_millis()
}

fn pressure_text(p: &Option<Pressure>) -> String {
    match p {
        Some(p) => format!(
            "pressure cpu {:.1} io {:.1} (the {})",
            p.cpu,
            p.io,
            match p.from {
                PressureFrom::Cgroup => "hub's cgroup",
                PressureFrom::Host => "host",
            }
        ),
        None => "pressure unknown".to_owned(),
    }
}

fn throttle_text(t: Option<Duration>) -> String {
    match t {
        Some(t) => format!("throttled {} ms", ms(t)),
        None => "no throttle known".to_owned(),
    }
}

/// The evidence as one line, for the stall file and the log.
pub fn evidence_line(e: &Evidence) -> String {
    match e {
        Evidence::Unavailable => "evidence unavailable".to_owned(),
        Evidence::Read {
            workers,
            throttled,
            pressure,
        } => {
            let w = workers
                .iter()
                .map(|w| {
                    format!(
                        "{} (state {}, wchan {}, ran {} ms, waited {} ms to run)",
                        w.thread,
                        w.state,
                        w.wchan,
                        ms(w.on_cpu),
                        ms(w.run_wait)
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            format!(
                "{}; {}; workers: {w}",
                throttle_text(*throttled),
                pressure_text(pressure)
            )
        }
    }
}

/// The machine's cause of the lateness LATE in the evidence, in words, if there is one: a worker waited on a run queue for
/// half of the lateness or more, the container was throttled, or the pressure of the CPU or the disk is over its bound.
pub fn machine_cause(late: Duration, e: &Evidence) -> Option<String> {
    machine_cause_in(late, e, true)
}

/// [`machine_cause`], with the disk's load counted only when DISK: a file call that the hub made on a worker is the
/// hub's whatever the load of the disk, so the disk's load is no cause where one is seen.
fn machine_cause_in(late: Duration, e: &Evidence, disk: bool) -> Option<String> {
    let Evidence::Read {
        workers,
        throttled,
        pressure,
    } = e
    else {
        return None;
    };
    if let Some(w) = workers
        .iter()
        .filter(|w| w.run_wait * 2 >= late)
        .max_by_key(|w| w.run_wait)
    {
        return Some(format!("{} waited {} ms to run", w.thread, ms(w.run_wait)));
    }
    if let Some(t) = throttled.filter(|t| *t > THROTTLE_BOUND) {
        return Some(format!("the container was throttled {} ms", ms(t)));
    }
    if let Some(p) = pressure {
        if p.cpu >= PSI_CPU_BOUND {
            return Some(format!("the CPU's pressure is {:.1}", p.cpu));
        }
        if disk && p.io >= PSI_IO_BOUND {
            return Some(format!("the disk's pressure is {:.1}", p.io));
        }
        if disk && stalled_by_disk(late, p) {
            return Some(format!(
                "the disk kept the cgroup waiting {} ms",
                ms(p.io_stalled)
            ));
        }
    }
    None
}

/// Whether the disk stalled the hub's cgroup for half of the lateness or more: some task of it waited for the disk that
/// long (`io_stalled`, the growth of the counter). The ten-second mean cannot show one short stall (a stall of 334 ms adds
/// 3.3 to it); the counter does.
fn stalled_by_disk(late: Duration, p: &Pressure) -> bool {
    !p.io_stalled.is_zero() && p.io_stalled * 2 >= late
}

/// Whether the disk is loaded: the mean pressure over its bound, or the counter's growth over half of the lateness.
fn io_loaded(late: Duration, e: &Evidence) -> bool {
    matches!(e, Evidence::Read { pressure: Some(p), .. } if p.io >= PSI_IO_BOUND || stalled_by_disk(late, p))
}

/// What a thread that sleeps in the disk's wait waits in: the one rule for it, whether a poll names the thread
/// ([`HeldPoll`]) or the evidence does ([`Worker`]).
#[derive(Clone, Debug, PartialEq, Eq)]
enum DiskWait {
    /// In a file call (`openat`, `read`, …) that the hub made on a thread that runs tasks: the hub's, whatever the load.
    FileCall(&'static str),
    /// In no call, for a page of the hub's own code: the machine's. UNMAPPED: the page of the pc is not mapped (it waits to
    /// run code it has not run); else the pc is in the binary or a library and the process maps no data file.
    Page { unmapped: bool },
    /// In no call, for a page of data that the hub maps, or with the pc in no code of the hub's, or with its mappings
    /// unknown: read by the hub's own code, so the hub's. The text says why.
    HubPage(String),
    /// No word of the call, or a call that is no file call: judged by the load of the disk.
    Unknown,
}

fn disk_wait(
    call: Option<super::Syscall>,
    pc: Option<u64>,
    pc_present: Option<bool>,
    maps: Option<&[super::Mapping]>,
) -> DiskWait {
    match call {
        Some(super::Syscall::In(nr)) => {
            super::file_call(nr).map_or(DiskWait::Unknown, DiskWait::FileCall)
        }
        Some(super::Syscall::Outside) => {
            let Some(maps) = maps else {
                return DiskWait::HubPage("the process's mappings could not be read".to_owned());
            };
            let in_image = pc.is_some_and(|pc| super::pc_in_image(pc, maps));
            let files = super::data_files(maps);
            if in_image && pc_present == Some(false) {
                DiskWait::Page { unmapped: true }
            } else if in_image && files.is_empty() {
                DiskWait::Page { unmapped: false }
            } else if files.is_empty() {
                DiskWait::HubPage(
                    "the program counter is in no code of the binary or a library".to_owned(),
                )
            } else {
                DiskWait::HubPage(format!("the process maps data files: {}", files.join(", ")))
            }
        }
        None => DiskWait::Unknown,
    }
}

impl Worker {
    /// What the worker waits in, when it sleeps in a file system's wait now.
    fn disk_wait(&self, maps: Option<&[super::Mapping]>) -> Option<DiskWait> {
        self.in_fs_wait()
            .then(|| disk_wait(self.call, self.pc, self.pc_present, maps))
    }
}

/// A worker that ran on the CPU for half of the lateness or more, or waits inside a file system now in a wait that the
/// hub made ([`DiskWait`]: a file call, a page of data it maps, or no word of the call). A worker that waits for a page of
/// its own code is the machine's, not busy.
fn busy_worker<'e>(
    late: Duration,
    e: &'e Evidence,
    maps: Option<&[super::Mapping]>,
) -> Option<&'e Worker> {
    let Evidence::Read { workers, .. } = e else {
        return None;
    };
    workers
        .iter()
        .filter(|w| {
            w.on_cpu * 2 >= late
                || matches!(
                    w.disk_wait(maps),
                    Some(DiskWait::FileCall(_) | DiskWait::HubPage(_) | DiskWait::Unknown)
                )
        })
        .max_by_key(|w| w.on_cpu)
}

/// The worker that waits in a file call now, when there is one: the hub's own call, made on a worker.
fn file_call_worker<'e>(
    e: &'e Evidence,
    maps: Option<&[super::Mapping]>,
) -> Option<(&'e Worker, &'static str)> {
    let Evidence::Read { workers, .. } = e else {
        return None;
    };
    workers.iter().find_map(|w| match w.disk_wait(maps) {
        Some(DiskWait::FileCall(name)) => Some((w, name)),
        _ => None,
    })
}

fn held_line(p: &HeldPoll) -> String {
    match &p.wait {
        Some((state, wchan)) => format!(
            "{} in {} for {} ms (state {state}, wchan {wchan}{})",
            p.thread,
            p.task,
            p.ms,
            match (p.file_call(), p.call) {
                (Some(name), _) => format!(", in the file call {name}"),
                (None, Some(super::Syscall::Outside)) => ", in no call".to_owned(),
                (None, _) => String::new(),
            }
        ),
        None => format!("{} in {} for {} ms", p.thread, p.task, p.ms),
    }
}

/// The verdict for one look. See the module for the four kinds.
pub fn judge(look: &Look<'_>) -> Verdict {
    if !look.held.is_empty() {
        // a worker asleep in the disk's wait inside a file call made that call itself, on a thread that runs tasks: the
        // hub's own code, named, whatever the load of the disk (a loaded disk makes the call slow, never the call's)
        let calls: Vec<String> = look
            .held
            .iter()
            .filter(|p| p.file_call().is_some())
            .map(held_line)
            .collect();
        if !calls.is_empty() {
            return Verdict::Held(calls);
        }
        // every held worker asleep in the disk's wait in no call at all waits for a page of a mapped file. When its program
        // counter is in the hub's own code (the binary or a library: a code path not run before, its page not in the
        // machine's cache) and the process maps no data file, no code of the hub's made it and none can move it off the
        // runtime: the machine's. A data file that the hub maps (a store, an index) is read by a fault in the hub's own
        // code: that is a hold, and it names the files.
        if look.held.iter().all(HeldPoll::in_page_wait) {
            let lines = || {
                look.held
                    .iter()
                    .map(held_line)
                    .collect::<Vec<_>>()
                    .join("; ")
            };
            // the one rule for a disk wait ([`disk_wait`]), thread by thread
            let waits: Vec<DiskWait> = look
                .held
                .iter()
                .map(|p| disk_wait(p.call, p.pc, p.pc_present, look.maps))
                .collect();
            if waits.iter().all(|w| matches!(w, DiskWait::Page { .. })) {
                // the page of the pc itself is not mapped: the thread waits to run code it has not run (a page of the binary
                // read from the disk), which the stores the hub maps do not change
                let unmapped = waits
                    .iter()
                    .all(|w| matches!(w, DiskWait::Page { unmapped: true }));
                return Verdict::Late(format!(
                    "late {} ms; held by the disk ({}): {}; {}",
                    ms(look.late),
                    if unmapped {
                        "every held worker waits for the page of its own code, which is not mapped yet, in no call"
                    } else {
                        "every held worker waits for a page of the hub's own binary or a library, in no call; the process maps no data file"
                    },
                    lines(),
                    evidence_line(&look.evidence)
                ));
            }
            let mut out: Vec<String> = look.held.iter().map(held_line).collect();
            out.extend(waits.into_iter().find_map(|w| match w {
                DiskWait::HubPage(why) => Some(why),
                _ => None,
            }));
            return Verdict::Held(out);
        }
        // every held worker sleeps uninterruptibly in the kernel (a file system, a page, a block, or the memory map that a
        // page read holds: `vm_mmap_pgoff`) while the disk is loaded: the disk's load, not the hub's call
        // A held worker in a futex wait waits for a lock; when another held worker sleeps in the disk's wait, that worker
        // may hold the lock, so the wait is the disk's too. Futex waits with no such worker beside them are a lock that
        // the hub's own code holds.
        let disk = look
            .held
            .iter()
            .all(|p| p.in_disk_sleep() || p.in_futex_wait())
            && look.held.iter().any(HeldPoll::in_disk_sleep);
        if disk && io_loaded(look.late, &look.evidence) {
            return Verdict::Late(format!(
                "late {} ms; held by the disk (every held worker waits in a file system, the disk is loaded): {}; {}",
                ms(look.late),
                look.held
                    .iter()
                    .map(held_line)
                    .collect::<Vec<_>>()
                    .join("; "),
                evidence_line(&look.evidence)
            ));
        }
        // every held worker waited on a run queue for half of its poll or more: the machine did not run it, so the poll
        // is not what held the thread (a poll that ran the whole time would have the time on the CPU instead)
        if let Evidence::Read { workers, .. } = &look.evidence
            && look.held.iter().all(|p| {
                workers
                    .iter()
                    .any(|w| w.thread == p.thread && ms(w.run_wait) * 2 >= p.ms)
            })
        {
            return Verdict::Late(format!(
                "late {} ms; every held worker waited on a run queue for half of its poll: {}; {}",
                ms(look.late),
                look.held
                    .iter()
                    .map(held_line)
                    .collect::<Vec<_>>()
                    .join("; "),
                evidence_line(&look.evidence)
            ));
        }
        return Verdict::Held(look.held.iter().map(held_line).collect());
    }
    if look.late <= look.threshold {
        return Verdict::Quiet;
    }
    let late = ms(look.late);
    match &look.evidence {
        Evidence::Unavailable => Verdict::Late(format!(
            "late {late} ms with no poll held past {} ms; {} (not proven: a warning)",
            ms(look.threshold),
            evidence_line(&look.evidence)
        )),
        e => {
            // a worker in a file call made it itself, whatever the disk's load: the disk's load is no cause then
            let call = file_call_worker(e, look.maps);
            if let Some(cause) = machine_cause_in(look.late, e, call.is_none()) {
                return Verdict::Late(format!(
                    "late {late} ms, held by the machine: {cause}; {}",
                    evidence_line(e)
                ));
            }
            if let Some(w) = busy_worker(look.late, e, look.maps) {
                let in_call = match call {
                    Some((c, name)) if c.tid == w.tid => format!(", in the file call {name}"),
                    _ => String::new(),
                };
                return Verdict::Held(vec![format!(
                    "late {late} ms; no named task; {} ran {} ms on the CPU (state {}, wchan {}{in_call}) with no load of the machine; {}",
                    w.thread,
                    ms(w.on_cpu),
                    w.state,
                    w.wchan,
                    evidence_line(e)
                )]);
            }
            // a worker that waits for a page of its own code, and nothing else: the machine's
            if let Evidence::Read { workers, .. } = e
                && let Some(w) = workers
                    .iter()
                    .find(|w| matches!(w.disk_wait(look.maps), Some(DiskWait::Page { .. })))
            {
                return Verdict::Late(format!(
                    "late {late} ms; held by the disk ({} waits for a page of its own code, in no call; state {}, wchan {}); {}",
                    w.thread,
                    w.state,
                    w.wchan,
                    evidence_line(e)
                ));
            }
            Verdict::Unexplained(format!(
                "late {late} ms with no poll held past {} ms, no machine cause and no worker on the CPU; {}",
                ms(look.threshold),
                evidence_line(e)
            ))
        }
    }
}

/// The unit's own `WatchdogSec` (the systemd unit of the hub; the control plane's `HANG_LIMIT` is the same 60 s): the
/// service manager restarts a hub whose pings stop for this long. A lateness the judge does not call a hold of the hub's
/// code reads as slow, so no ping is held for it, until it has lasted this long: then the beat reads as it stands and the
/// ping stops, because a runtime that is late for a minute for no reason the evidence shows is dead.
pub const WATCHDOG_SEC: Duration = Duration::from_secs(60);

/// Whether a canary late by LATE reads `Slow` for the control plane (`saman::beat`): the verdict V is the machine's or
/// unexplained, and the lateness is under [`WATCHDOG_SEC`]. A hold of the hub's code ([`Verdict::Held`]) never reads slow.
pub fn reads_slow(v: &Verdict, late: Duration) -> bool {
    matches!(v, Verdict::Late(_) | Verdict::Unexplained(_)) && late < WATCHDOG_SEC
}

// ---- the readers' parsing: pure, with a fixture each ----

/// The share of the host's CPU ticks that were not idle between two reads of `host_cpu_load_info`: [user, system, idle,
/// nice] (macOS, `host_statistics64`), in percent; none when no tick passed.
pub fn busy_percent(prev: [u64; 4], now: [u64; 4]) -> Option<f64> {
    let d = |i: usize| now[i].saturating_sub(prev[i]);
    let total = d(0) + d(1) + d(2) + d(3);
    (total > 0).then(|| (total - d(2)) as f64 * 100.0 / total as f64)
}

/// The evidence of a process-wide reader (macOS: `getrusage` and `host_statistics64`, which give no thread's wait to
/// run, no throttle and no disk pressure): the CPU time the process used over the lateness as one worker, and the host's
/// busy share as the CPU pressure.
pub fn process_evidence(cpu_used: Duration, host_busy: Option<f64>) -> Evidence {
    Evidence::Read {
        workers: vec![Worker {
            thread: "process".to_owned(),
            tid: -1,
            state: String::new(),
            wchan: String::new(),
            on_cpu: cpu_used,
            run_wait: Duration::ZERO,
            call: None,
            pc: None,
            pc_present: None,
        }],
        throttled: None,
        pressure: host_busy.map(|cpu| Pressure {
            cpu,
            io: 0.0,
            io_stalled: Duration::ZERO,
            from: PressureFrom::Host,
        }),
    }
}

/// The two totals of `/proc/self/task/TID/schedstat`: the time on the CPU and the wait on a run queue (ns).
pub fn parse_schedstat(text: &str) -> Option<(Duration, Duration)> {
    let mut f = text.split_whitespace();
    let on_cpu: u64 = f.next()?.parse().ok()?;
    let wait: u64 = f.next()?.parse().ok()?;
    Some((Duration::from_nanos(on_cpu), Duration::from_nanos(wait)))
}

/// `throttled_usec` of a cgroup's `cpu.stat`.
pub fn parse_throttled(text: &str) -> Option<Duration> {
    text.lines().find_map(|l| {
        let us: u64 = l.strip_prefix("throttled_usec ")?.trim().parse().ok()?;
        Some(Duration::from_micros(us))
    })
}

/// The `some avg10` of a pressure file (`cpu.pressure`, `io.pressure`, `/proc/pressure/*`).
pub fn parse_pressure(text: &str) -> Option<f64> {
    let some = text.lines().find(|l| l.starts_with("some "))?;
    some.split_whitespace()
        .find_map(|f| f.strip_prefix("avg10="))?
        .parse()
        .ok()
}

/// The folder of the process's own cgroup (v2) from `/proc/self/cgroup`: `0::/path` is `/sys/fs/cgroup/path`; none for a
/// cgroup v1 host or a file that names none.
pub fn cgroup_dir(proc_cgroup: &str) -> Option<String> {
    let path = proc_cgroup.lines().find_map(|l| l.strip_prefix("0::"))?;
    let path = path.trim();
    Some(if path == "/" || path.is_empty() {
        "/sys/fs/cgroup".to_owned()
    } else {
        format!("/sys/fs/cgroup{path}")
    })
}

/// The pressure from the files read: the hub's cgroup first (`cpu.pressure`, `io.pressure` in its folder), the host's
/// `/proc/pressure` files only when a cgroup file is missing (in a container the host's is not the hub's).
pub fn pressure_from(
    cgroup_cpu: Option<&str>,
    cgroup_io: Option<&str>,
    host_cpu: Option<&str>,
    host_io: Option<&str>,
) -> Option<Pressure> {
    let pick = |own: Option<&str>, host: Option<&str>| -> Option<(f64, PressureFrom)> {
        match own {
            Some(t) => parse_pressure(t).map(|v| (v, PressureFrom::Cgroup)),
            None => host
                .and_then(parse_pressure)
                .map(|v| (v, PressureFrom::Host)),
        }
    };
    let (cpu, cpu_from) = pick(cgroup_cpu, host_cpu)?;
    let (io, _) = pick(cgroup_io, host_io)?;
    Some(Pressure {
        cpu,
        io,
        // the growth of the counter is the reader's, from two looks ([`parse_pressure_total`])
        io_stalled: Duration::ZERO,
        from: cpu_from,
    })
}

/// The `some total=` of a pressure file: the time (us, since the start) in which some task waited, as a duration.
pub fn parse_pressure_total(text: &str) -> Option<Duration> {
    let some = text.lines().find(|l| l.starts_with("some "))?;
    let us: u64 = some
        .split_whitespace()
        .find_map(|f| f.strip_prefix("total="))?
        .parse()
        .ok()?;
    Some(Duration::from_micros(us))
}

#[cfg(test)]
mod tests;
