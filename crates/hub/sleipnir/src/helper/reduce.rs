//! The reducer (docs/develop/sleipnir.md, "The reducer"): njosn's events in, the recording out. Pure: it reads no file
//! and asks no process. What it needs from the stage (the mounts, the units, the compile units) is in [`Tables`].
//!
//! Rule 0: a read that cannot be seen, placed or attributed is a typed loss, never a silent gap. A unit's losses make that
//! unit incomplete; the losses of a task that belongs to no unit make the whole stage incomplete.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use forseti::recorded::{
    CompileUnit, Loss, LossReason, Outcome, Read, ReadKind, Recorded, TraceTables, UnitReads,
    Verdict,
};
use njosn::{
    Call, CallKind, Event, MountClass, MountTable, SockAddr, TaskId, WriteLog, WriteSite, Writer,
};
use regex::Regex;

/// What a compile unit may read: the tree-relative files that its dep-info and package list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompileSpec {
    pub lines: Vec<String>,
}

/// Everything about the stage that the reducer reads a path or a task against.
#[derive(Clone, Debug, Default)]
pub struct Tables {
    /// The job's mounts, each with its class.
    pub mounts: MountTable,
    /// The program of a unit (a test binary, an extracted tool) to the unit's name. A program that is not here by its path
    /// is found by its file name when exactly one entry has that name (the run step executes copies of the build
    /// step's binaries in an extract folder; the hash in the name says which binary).
    pub exec_units: BTreeMap<PathBuf, String>,
    /// The programs that the build step made, each to the hash of the compile unit that made it. A unit that runs one
    /// whose compile unit is not in the unit's own closure (`edges`) reads another package's code through it.
    pub output_hashes: BTreeMap<PathBuf, String>,
    /// The programs that run a compile unit's code (a build script) to the compile unit's hash.
    pub compile_exes: BTreeMap<PathBuf, String>,
    /// A compile unit's hash to what it may read.
    pub compile_units: BTreeMap<String, CompileSpec>,
    /// A unit to the compile units that it links (a wider closure is safe).
    pub edges: BTreeMap<String, Vec<String>>,
    /// The preset's patterns for naming a compile unit from a task.
    pub trace: TraceTables,
    /// Output files and folders that the build step names (the artifacts of its messages, fresh or built): a read of one,
    /// or of a file under one, is not stale.
    pub outputs_named: BTreeSet<PathBuf>,
}

/// What a task belongs to: its unit, and the compile unit that it works for.
#[derive(Clone, Debug, Default)]
struct Owner {
    unit: Option<String>,
    compile: Option<String>,
}

#[derive(Default)]
struct UnitAcc {
    reads: BTreeSet<Read>,
    losses: BTreeSet<Loss>,
}

struct Patterns {
    argv: Option<Regex>,
    exe: Option<Regex>,
    /// Only a program that this matches is a compile (none: any program).
    compile_exe: Option<Regex>,
}

fn pattern(text: &str, name: &str, losses: &mut BTreeSet<Loss>) -> Option<Regex> {
    if text.is_empty() {
        return None;
    }
    match Regex::new(text) {
        Ok(r) => Some(r),
        Err(_) => {
            // a pattern that is not a pattern: nothing can be named from it, and that is said
            losses.insert(Loss {
                reason: LossReason::UnreadPath,
                path: Some(name.into()),
            });
            None
        }
    }
}

fn group1(re: &Regex, text: &str) -> Option<String> {
    re.captures(text)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

struct Reducer<'a> {
    t: &'a Tables,
    pats: Patterns,
    /// The unit of a program by its file name; none for a name that two entries share.
    exec_names: HashMap<OsString, Option<String>>,
    tasks: HashMap<TaskId, Owner>,
    units: BTreeMap<String, UnitAcc>,
    stage: UnitAcc,
    /// Who made a path, of any kind; and who made it of the units only.
    made: WriteLog,
    by_unit: WriteLog,
    /// A compile unit that ran, and the first read outside its lines.
    compile_ran: BTreeMap<String, Option<String>>,
    /// A loopback connect that waits for its [`Event::Owner`].
    connects: HashMap<u64, TaskId>,
    counts: BTreeMap<String, u64>,
}

impl<'a> Reducer<'a> {
    fn new(t: &'a Tables) -> Reducer<'a> {
        let mut stage = UnitAcc::default();
        let pats = Patterns {
            argv: pattern(
                &t.trace.compile_from_argv,
                "compile_from_argv",
                &mut stage.losses,
            ),
            exe: pattern(
                &t.trace.build_script_from_exe,
                "build_script_from_exe",
                &mut stage.losses,
            ),
            compile_exe: pattern(&t.trace.compile_exe, "compile_exe", &mut stage.losses),
        };
        // a file name that two entries share names no unit
        let mut exec_names: HashMap<OsString, Option<String>> = HashMap::new();
        for (path, unit) in &t.exec_units {
            if let Some(name) = path.file_name() {
                exec_names
                    .entry(name.to_os_string())
                    .and_modify(|u| *u = None)
                    .or_insert_with(|| Some(unit.clone()));
            }
        }
        Reducer {
            t,
            pats,
            exec_names,
            tasks: HashMap::new(),
            units: BTreeMap::new(),
            stage,
            made: WriteLog::new(),
            by_unit: WriteLog::new(),
            compile_ran: BTreeMap::new(),
            connects: HashMap::new(),
            counts: BTreeMap::new(),
        }
    }

    fn owner(&self, task: &TaskId) -> Owner {
        self.tasks.get(task).cloned().unwrap_or_default()
    }

    fn acc(&mut self, unit: &Option<String>) -> &mut UnitAcc {
        match unit {
            Some(u) => self.units.entry(u.clone()).or_default(),
            None => &mut self.stage,
        }
    }

    fn lose(&mut self, task: &TaskId, reason: LossReason, path: Option<&Path>) {
        let unit = self.owner(task).unit;
        self.acc(&unit).losses.insert(Loss {
            reason,
            path: path.map(|p| p.to_string_lossy().into_owned()),
        });
    }

    fn event(&mut self, e: Event) {
        match e {
            Event::Born { task, parent } => {
                let inherited = parent.map(|p| self.owner(&p)).unwrap_or_default();
                self.tasks.entry(task).or_insert(inherited);
            }
            Event::Exec { task, exe, argv } => self.exec(task, &exe, &argv),
            Event::Gone { task } => {
                self.tasks.remove(&task);
            }
            Event::Loss { task, loss } => {
                let unit = task.and_then(|t| self.owner(&t).unit);
                self.acc(&unit).losses.insert(loss);
            }
            Event::Owner { call, owner } => {
                if let Some(task) = self.connects.remove(&call) {
                    let mine = self.owner(&task).unit;
                    let theirs = owner.map(|o| self.owner(&o).unit);
                    // the same unit (or the stage itself) on both ends is not data between units
                    if theirs.as_ref() != Some(&mine) {
                        self.lose(&task, LossReason::CrossUnit, None);
                    }
                }
            }
            Event::Call(c) => self.call(&c),
        }
    }

    fn exec(&mut self, task: TaskId, exe: &Path, argv: &[std::ffi::OsString]) {
        let mut o = self.owner(&task);
        let unit = self.t.exec_units.get(exe).or_else(|| {
            // a copy of a unit's program (the run step's extract folder): its file name has the unit's hash
            exe.file_name()
                .and_then(|n| self.exec_names.get(n))
                .and_then(Option::as_ref)
        });
        if let Some(u) = unit {
            o.unit = Some(u.clone());
            self.units.entry(u.clone()).or_default();
        }
        let joined = argv
            .iter()
            .map(|a| a.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ");
        let exe_text = exe.to_string_lossy();
        // only a real compile counts: a caching wrapper has the compile's argv and runs none on a hit
        let is_compile = self
            .pats
            .compile_exe
            .as_ref()
            .is_none_or(|re| re.is_match(&exe_text));
        let hash = self
            .t
            .compile_exes
            .get(exe)
            .cloned()
            .or_else(|| {
                self.pats
                    .argv
                    .as_ref()
                    .filter(|_| is_compile)
                    .and_then(|re| group1(re, &joined))
            })
            .or_else(|| self.pats.exe.as_ref().and_then(|re| group1(re, &exe_text)));
        if let Some(h) = hash
            && self.t.compile_units.contains_key(&h)
        {
            self.compile_ran.entry(h.clone()).or_insert(None);
            o.compile = Some(h);
        }
        let unit_now = o.unit.clone();
        self.tasks.insert(task, o);
        // A program that the build step made from another package's code: the unit reads that code through it, and the
        // code is not in the unit's closure, so the unit's key would not hold it (audit L3).
        if let Some(u) = unit_now
            && let Some(h) = self.t.output_hashes.get(exe)
            && !self
                .t
                .edges
                .get(&u)
                .is_some_and(|closure| closure.contains(h))
        {
            self.lose(&task, LossReason::CrossUnit, Some(exe));
        }
    }

    fn call(&mut self, c: &Call) {
        *self
            .counts
            .entry(format!("{:?}", c.kind).to_lowercase())
            .or_insert(0) += 1;
        let name = njosn::call_name(c.nr).unwrap_or("");
        if matches!(name, "mount" | "umount2" | "pivot_root") {
            self.lose(&c.task, LossReason::TreeChanged, None);
            return;
        }
        match c.kind {
            CallKind::Open | CallKind::Stat | CallKind::List | CallKind::Exec if !c.writes() => {
                self.reads(c, false);
            }
            CallKind::Open | CallKind::Change => {
                // a write does not hide a read: what the call needed of the old file is an input (F2, R1)
                self.write_reads(c);
                self.writes(c, name);
            }
            CallKind::Socket => self.socket(c, name),
            _ => {}
        }
    }

    /// The reads of a call that writes: an open for reading and writing reads the old content; a creating or truncating
    /// open and every change call depends on the path's existence. Only for a path under the tree: what the job's own
    /// folders hold (outputs, scratch) is not tracked content.
    fn write_reads(&mut self, c: &Call) {
        const O_ACCMODE: u64 = 0o3;
        const O_RDWR: u64 = 0o2;
        const O_CREAT_TRUNC: u64 = 0o100 | 0o1000;
        let Some(last) = c.resolved.last() else {
            return;
        };
        let Some((class, _)) = self.t.mounts.class_of(&last.path) else {
            return;
        };
        let content = c.kind == CallKind::Open && c.flags & O_ACCMODE == O_RDWR;
        let existence = c.kind == CallKind::Change || c.flags & O_CREAT_TRUNC != 0;
        match class {
            MountClass::Tree if content => self.reads(c, false),
            MountClass::Tree if existence => self.reads(c, true),
            MountClass::Output if content => self.reads(c, false),
            _ => {}
        }
    }

    /// The writer's name: its unit, or the stage.
    fn writer(&self, task: &TaskId) -> Writer {
        match self.owner(task).unit {
            Some(u) => Writer::Unit(u),
            None => Writer::Stage,
        }
    }

    fn writes(&mut self, c: &Call, name: &str) {
        let Some(last) = c.resolved.last() else {
            if c.path.is_some() {
                self.lose(&c.task, LossReason::UnreadPath, c.path.as_deref());
            }
            return;
        };
        let class = self.t.mounts.class_of(&last.path);
        if let Some((MountClass::Tree, _)) = class {
            let new_link =
                matches!(name, "symlink" | "symlinkat" | "link" | "linkat") && c.flags == 1;
            let dir_moved =
                matches!(name, "rename" | "renameat" | "renameat2" | "rmdir") && last.dir;
            if new_link || dir_moved {
                self.lose(&c.task, LossReason::TreeChanged, Some(&last.path));
                return;
            }
        }
        if let Some((MountClass::Tree | MountClass::Output | MountClass::Scratch, _)) = class {
            let by = self.writer(&c.task);
            let site = WriteSite::Path(last.path.clone());
            if let Writer::Unit(_) = by {
                self.by_unit.wrote(site.clone(), by.clone());
            }
            self.made.wrote(site, by);
        }
    }

    /// The reads of a call's path. EXISTENCE: the end of the path is read as "is there, and what kind" (`Exists` for a
    /// folder, else `Stat`), never as content.
    fn reads(&mut self, c: &Call, existence: bool) {
        if c.resolved.is_empty() {
            if c.path.is_some() {
                self.lose(&c.task, LossReason::UnreadPath, c.path.as_deref());
            }
            return;
        }
        let last = c.resolved.len() - 1;
        for (i, step) in c.resolved.iter().enumerate() {
            let kind = if i < last {
                // a link on the way: its text is read
                if !step.link {
                    continue;
                }
                ReadKind::Content
            } else {
                match (c.kind, step.exists, step.dir) {
                    (CallKind::List, _, _) => ReadKind::List,
                    (_, true, true) => ReadKind::Exists,
                    (_, true, false) if existence => ReadKind::Stat,
                    (CallKind::Open | CallKind::Exec, true, false) => ReadKind::Content,
                    _ => ReadKind::Stat,
                }
            };
            self.read(&c.task, &step.path, kind, step.exists);
        }
    }

    fn read(&mut self, task: &TaskId, path: &Path, kind: ReadKind, exists: bool) {
        // every path walk starts at `/`: a stat or an open of it as a folder is a step, no input. Its listing reads names.
        if path == Path::new("/") && kind != ReadKind::List {
            return;
        }
        let Some((class, mount)) = self.t.mounts.class_of(path) else {
            self.lose(task, LossReason::Escape, Some(path));
            return;
        };
        let owner = self.owner(task);
        let site = WriteSite::Path(path.to_path_buf());
        // data that passes from one unit to another through a file: another unit's write, or the stage's own write
        // (a file the stage made is not the tree's content either). The stage builds the output folders, so a unit
        // reads its binaries there: only a write by another unit counts for those.
        if let Some(u) = &owner.unit {
            let by = Writer::Unit(u.clone());
            let crossed = match class {
                MountClass::Tree | MountClass::Scratch => self.made.read(&site, &by).is_some(),
                MountClass::Output => self.by_unit.read(&site, &by).is_some(),
                _ => false,
            };
            if crossed {
                self.lose(task, LossReason::CrossUnit, Some(path));
                return;
            }
        }
        match class {
            MountClass::GitDir => self.lose(task, LossReason::GitDir, Some(path)),
            MountClass::Output => {
                // a read by a task of no unit (cargo, nextest, the stage's script) is the build tool's own: it keys
                // nothing, whatever an older job left in the folder. A unit's read of an old file is stale unless the
                // build step names it.
                if owner.unit.is_some() && !self.made.made(&site) && !self.output_named(path) {
                    self.lose(task, LossReason::StaleOutput, Some(path));
                }
            }
            MountClass::Artifact | MountClass::Scratch | MountClass::Kernel => {}
            // a probe finds nothing: a file that is there is an input that no key holds
            MountClass::Probe => {
                if exists {
                    self.lose(task, LossReason::Escape, Some(path));
                }
            }
            MountClass::Tree => {
                // what the job made is its own content, not an input
                if self.made.made(&site) {
                    return;
                }
                let rel = path.strip_prefix(&mount).unwrap_or(path);
                let Some(rel) = rel.to_str() else {
                    self.lose(task, LossReason::UnreadPath, Some(path));
                    return;
                };
                let rel = if rel.is_empty() { "." } else { rel };
                self.tree_read(&owner, rel, kind);
            }
        }
    }

    /// PATH, or a folder above it, is named by the build step.
    fn output_named(&self, path: &Path) -> bool {
        path.ancestors().any(|a| self.t.outputs_named.contains(a))
    }

    fn tree_read(&mut self, owner: &Owner, rel: &str, kind: ReadKind) {
        let read = Read {
            path: rel.to_string(),
            kind,
        };
        if let Some(u) = &owner.unit {
            self.units.entry(u.clone()).or_default().reads.insert(read);
            return;
        }
        if let Some(h) = &owner.compile {
            // the audit: a compile unit reads only what its lines list
            let listed = self
                .t
                .compile_units
                .get(h)
                .is_some_and(|c| c.lines.iter().any(|l| l == rel));
            if !listed
                && let Some(first) = self.compile_ran.get_mut(h)
                && first.is_none()
            {
                *first = Some(rel.to_string());
            }
        }
        // a build tool's read is a stage input, whatever a compile unit's lines list (audit F1: a file that some unit
        // lists, such as the stage's own script or the root `Cargo.toml`, still steers every unit)
        self.stage.reads.insert(read);
    }

    fn socket(&mut self, c: &Call, name: &str) {
        let Some(addr) = &c.addr else { return };
        match (addr, name) {
            (SockAddr::Inet(a), "connect") if a.ip().is_loopback() => {
                self.connects.insert(c.seq, c.task);
            }
            (SockAddr::Inet(a), _) if a.ip().is_loopback() => {}
            (SockAddr::Inet(_), _) => self.lose(&c.task, LossReason::Network, None),
            (SockAddr::Unix(_) | SockAddr::Abstract(_), _) => {
                let site = match addr {
                    SockAddr::Unix(p) => WriteSite::Path(p.clone()),
                    SockAddr::Abstract(n) => WriteSite::Abstract(n.clone()),
                    _ => return,
                };
                if name == "bind" {
                    let by = self.writer(&c.task);
                    if let Writer::Unit(_) = by {
                        self.by_unit.wrote(site.clone(), by.clone());
                    }
                    self.made.wrote(site, by);
                } else if let Writer::Unit(u) = self.writer(&c.task)
                    && self.by_unit.read(&site, &Writer::Unit(u)).is_some()
                {
                    self.lose(&c.task, LossReason::CrossUnit, None);
                }
            }
            (SockAddr::Other(_), _) => {}
        }
    }

    fn finish(self) -> Recorded {
        let t = self.t;
        let compile = t
            .compile_units
            .iter()
            .map(|(h, spec)| {
                let verdict = match self.compile_ran.get(h) {
                    None => Verdict::NotRun,
                    Some(None) => Verdict::Trusted,
                    Some(Some(path)) => Verdict::Untrusted { path: path.clone() },
                };
                let mut lines = spec.lines.clone();
                lines.sort();
                lines.dedup();
                (h.clone(), CompileUnit { lines, verdict })
            })
            .collect();
        let units = self
            .units
            .into_iter()
            .map(|(u, acc)| {
                // a unit with no row has no known compile closure: its sources are not in its key (audit R7)
                let known = t.edges.get(&u);
                let compile = known.cloned().unwrap_or_default();
                let mut losses = acc.losses;
                if known.is_none() {
                    losses.insert(Loss {
                        reason: LossReason::UnauditedCompile,
                        path: Some(u.clone()),
                    });
                }
                (
                    u,
                    UnitReads {
                        reads: acc.reads.into_iter().collect(),
                        compile,
                        losses: losses.into_iter().collect(),
                        aborted: 0,
                    },
                )
            })
            .collect();
        let outcome = if self.stage.losses.is_empty() {
            Outcome::Complete
        } else {
            Outcome::Incomplete(self.stage.losses.into_iter().collect())
        };
        Recorded {
            outcome,
            stage_wide: self.stage.reads.into_iter().collect(),
            units,
            compile,
            facts: BTreeMap::new(),
            counts: self.counts,
            aborted: 0,
            answer_ns: vec![],
        }
    }
}

/// The recording of one stage, from its events in order.
pub fn reduce(events: impl Iterator<Item = Event>, t: &Tables) -> Recorded {
    let mut r = Reducer::new(t);
    for e in in_number_order(events.collect()) {
        r.event(e);
    }
    r.finish()
}

/// The events with their calls in the order of the call numbers. Two answering threads send in their own order, but a
/// call's number is taken before the call goes on, so the call that came first has the lower number. The calls go back
/// into the places that calls had; the other events (a task born, a program run, a task gone) stay where they were (audit
/// R9). Equal numbers keep their order.
fn in_number_order(events: Vec<Event>) -> Vec<Event> {
    let mut slots: Vec<Option<Event>> = events.into_iter().map(Some).collect();
    let seq = |e: &Option<Event>| match e {
        Some(Event::Call(c)) => Some(c.seq),
        _ => None,
    };
    let places: Vec<usize> = (0..slots.len())
        .filter(|i| seq(&slots[*i]).is_some())
        .collect();
    let mut order = places.clone();
    order.sort_by_key(|i| seq(&slots[*i]));
    let moved: Vec<Option<Event>> = order.iter().map(|i| slots[*i].take()).collect();
    for (place, e) in places.into_iter().zip(moved) {
        slots[place] = e;
    }
    slots.into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    mod rk;
}
