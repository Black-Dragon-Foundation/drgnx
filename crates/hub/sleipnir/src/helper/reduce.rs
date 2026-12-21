//! The reducer (docs/develop/sleipnir.md, "The reducer"): njosn's events in, the recording out. Pure: it reads no file
//! and asks no process. What it needs from the stage (the mounts, the units, the compile units) is in [`Tables`].
//!
//! Rule 0: a read that cannot be seen, placed or attributed is a typed loss, never a silent gap. A unit's losses make that
//! unit incomplete; the losses of a task that belongs to no unit make the whole stage incomplete.
//!
//! Design 15.3: a path that did not resolve is placed by its text (made lexical) when no link that the job made is on its
//! way. Under a mount whose key holds it (the image, an artifact, the kernel's files, the job's scratch, the build tool's
//! outputs) it is no loss; under the tree it is a read of its owner, with each folder on the way. A git object read by
//! its name holds what its name says. A task's unit is the unit of its process tree, found before the first event is
//! reduced; an owner that is not certain (a task that ran the programs of two units, and its subtree) is the stage's, so
//! its reads key every unit.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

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

/// PATH made lexical: a `.` goes, a `..` takes off the last name (never above `/`). WALKED: each path that the walk named
/// on the way, in order (the names that a `..` took off included, the end last unless a `..` ends the path).
fn lexical(path: &Path) -> (PathBuf, Vec<PathBuf>) {
    let mut end = PathBuf::from("/");
    let mut walked = Vec::new();
    for c in path.components() {
        match c {
            Component::Normal(n) => {
                end.push(n);
                walked.push(end.clone());
            }
            Component::ParentDir => {
                end.pop();
            }
            Component::RootDir | Component::CurDir | Component::Prefix(_) => {}
        }
    }
    (end, walked)
}

/// PATH is a kernel link to a task's folder or descriptor (`/proc/<pid>/cwd`, `root`, `fd/N`, the same under
/// `task/<tid>`, `/dev/fd`, `/dev/stdin`, `/dev/stdout`, `/dev/stderr`): njosn does not follow it (docs/develop/njosn.md,
/// "Paths the helper cannot place"), so what is behind it is not known.
fn task_link(path: &Path) -> bool {
    let c: Vec<&str> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => n.to_str(),
            _ => None,
        })
        .collect();
    let pid = |s: &str| s == "self" || s == "thread-self" || s.bytes().all(|b| b.is_ascii_digit());
    let own = |rest: &[&str]| matches!(rest, ["cwd" | "root"] | ["fd", _]);
    match c.as_slice() {
        ["proc", p, "task", t, rest @ ..] if pid(p) && pid(t) => own(rest),
        ["proc", p, rest @ ..] if pid(p) => own(rest),
        ["dev", "fd" | "stdin" | "stdout" | "stderr"] => true,
        _ => false,
    }
}

/// REL (a path under a git folder, or under its object store) names a git object by its hash: a loose object
/// (`ab/<38 or 62 hex>`) or a pack, its index or its reverse index (`pack/pack-<40 or 64 hex>.pack|idx|rev`).
fn git_object_name(rel: &str) -> bool {
    let hex = |s: &str, lens: &[usize]| {
        lens.contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    let rel = rel.strip_prefix("objects/").unwrap_or(rel);
    if let Some(name) = rel.strip_prefix("pack/pack-") {
        return name
            .split_once('.')
            .is_some_and(|(h, ext)| hex(h, &[40, 64]) && matches!(ext, "pack" | "idx" | "rev"));
    }
    rel.split_once('/')
        .is_some_and(|(d, f)| hex(d, &[2]) && hex(f, &[38, 62]))
}

struct Reducer<'a> {
    t: &'a Tables,
    pats: Patterns,
    /// The unit of a program by its file name; none for a name that two entries share.
    exec_names: HashMap<OsString, Option<String>>,
    /// The unit of each task, from its process tree over all the events ([`Reducer::plan_owners`]); none for a task of
    /// the stage or of an owner that is not certain.
    units_of: HashMap<TaskId, Option<String>>,
    /// The compile unit that a task works for (the latest program it ran names it; a child starts with its parent's).
    compiles: HashMap<TaskId, Option<String>>,
    /// The links that the job made: a path that did not resolve and goes through one has no known place.
    links: BTreeSet<PathBuf>,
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
            units_of: HashMap::new(),
            compiles: HashMap::new(),
            links: BTreeSet::new(),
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
        Owner {
            unit: self.units_of.get(task).cloned().flatten(),
            compile: self.compiles.get(task).cloned().flatten(),
        }
    }

    /// The unit of a program: by its path, else by its file name (a copy of a unit's program in the run step's extract
    /// folder has the unit's hash in its name).
    fn unit_of_exe(&self, exe: &Path) -> Option<String> {
        self.t
            .exec_units
            .get(exe)
            .or_else(|| {
                exe.file_name()
                    .and_then(|n| self.exec_names.get(n))
                    .and_then(Option::as_ref)
            })
            .cloned()
    }

    /// Design 15.3 (2): the unit of each task, from all the events before the first is reduced, so the order of the
    /// events in the file does not matter (a thread seen before its process's program). A task's unit is the unit of the
    /// program that it ran, else its parent's. A task that ran the programs of two units has no certain owner: it and its
    /// subtree are the stage's, so their reads key every unit (a miss, never a wrong hit).
    fn plan_owners(&mut self, events: &[Event]) {
        let mut parent: HashMap<TaskId, TaskId> = HashMap::new();
        // the unit of the programs that a task ran; none when they name two units
        let mut own: HashMap<TaskId, Option<String>> = HashMap::new();
        for e in events {
            match e {
                Event::Born {
                    task,
                    parent: Some(p),
                } => {
                    parent.entry(*task).or_insert(*p);
                }
                Event::Exec { task, exe, .. } => {
                    if let Some(u) = self.unit_of_exe(exe) {
                        own.entry(*task)
                            .and_modify(|o| {
                                if o.as_ref() != Some(&u) {
                                    *o = None;
                                }
                            })
                            .or_insert(Some(u));
                    }
                }
                _ => {}
            }
        }
        let mut units_of: HashMap<TaskId, Option<String>> = HashMap::new();
        let tasks: Vec<TaskId> = parent.keys().chain(own.keys()).copied().collect();
        for t in tasks {
            let mut chain = Vec::new();
            let mut seen = HashSet::new();
            let mut cur = Some(t);
            let unit = loop {
                let Some(c) = cur else { break None };
                if let Some(u) = units_of.get(&c) {
                    break u.clone();
                }
                chain.push(c);
                if let Some(u) = own.get(&c) {
                    break u.clone();
                }
                // a loop of parents (a broken file) names no unit
                if !seen.insert(c) {
                    break None;
                }
                cur = parent.get(&c).copied();
            };
            for c in chain {
                units_of.insert(c, unit.clone());
            }
        }
        self.units_of = units_of;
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
                let inherited = parent.and_then(|p| self.owner(&p).compile);
                self.compiles.entry(task).or_insert(inherited);
            }
            Event::Exec { task, exe, argv } => self.exec(task, &exe, &argv),
            Event::Gone { task } => {
                self.compiles.remove(&task);
            }
            Event::Loss {
                task: Some(task),
                loss:
                    Loss {
                        reason: reason @ (LossReason::UnreadPath | LossReason::PidInvisible),
                        path: Some(path),
                    },
            } => self.unresolved(&task, reason, Path::new(&path), None, false),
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
        // the task's unit is known already (`plan_owners`); a unit's program still gives the unit its row
        if let Some(u) = self.unit_of_exe(exe) {
            self.units.entry(u).or_default();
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
            self.compiles.insert(task, Some(h));
        }
        let unit_now = self.owner(&task).unit;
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
            if let Some(p) = &c.path {
                self.unresolved(&c.task, LossReason::UnreadPath, p, c.base.as_deref(), true);
            }
            return;
        };
        let class = self.t.mounts.class_of(&last.path);
        let new_link = matches!(name, "symlink" | "symlinkat" | "link" | "linkat") && c.flags == 1;
        if new_link {
            self.links.insert(last.path.clone());
        }
        if let Some((MountClass::Tree, _)) = class {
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
            if let Some(p) = &c.path {
                self.unresolved(&c.task, LossReason::UnreadPath, p, c.base.as_deref(), false);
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
            MountClass::GitDir => {
                // an object read by its name holds what its name says (design 15.3): no ref, no listing, no absent object
                let named = exists
                    && kind != ReadKind::List
                    && path
                        .strip_prefix(&mount)
                        .ok()
                        .and_then(Path::to_str)
                        .is_some_and(git_object_name);
                if !named {
                    self.lose(task, LossReason::GitDir, Some(path));
                }
            }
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

    /// Design 15.3 (1): PATH (relative to BASE, when it is relative) did not resolve; REASON is the loss that it is when
    /// it cannot be placed. It is placed by its text, made lexical, unless a link that the job made is on its way (its
    /// target is not known). A covered mount holds it: the image, an artifact or the kernel's files for every task; the
    /// job's scratch and outputs as a read does (the write log decides). A tree path is a read of its owner, with each
    /// folder on the way. A WRITE is placed only where no later read depends on its log: the image, the kernel's files,
    /// and the outputs of a task of no unit.
    fn unresolved(
        &mut self,
        task: &TaskId,
        reason: LossReason,
        path: &Path,
        base: Option<&Path>,
        write: bool,
    ) {
        let full = match base {
            _ if path.is_absolute() => path.to_path_buf(),
            Some(b) if b.is_absolute() => b.join(path),
            // a relative path with no place
            _ => return self.lose(task, reason, Some(path)),
        };
        let (end, walked) = lexical(&full);
        // a link that the job made, or a kernel link to a task's folder or descriptor (njosn cannot follow those): the
        // target is not known
        if walked
            .iter()
            .chain([&end])
            .any(|p| self.links.contains(p) || task_link(p))
        {
            return self.lose(task, reason, Some(path));
        }
        let Some((class, mount)) = self.t.mounts.class_of(&end) else {
            return self.lose(task, reason, Some(path));
        };
        let unit = self.owner(task).unit;
        match class {
            MountClass::Artifact | MountClass::Kernel => {}
            MountClass::Output if write && unit.is_none() => {}
            MountClass::Output | MountClass::Scratch if !write => {
                self.read(task, &end, ReadKind::Content, true);
            }
            MountClass::Tree if !write => {
                for folder in walked
                    .iter()
                    .filter(|w| w.starts_with(&mount) && **w != mount && **w != end)
                {
                    self.read(task, folder, ReadKind::Stat, true);
                }
                self.read(task, &end, ReadKind::Content, true);
            }
            // an unresolved path under `.git` is no object read by its name
            MountClass::GitDir if !write => self.lose(task, LossReason::GitDir, Some(&end)),
            MountClass::Output
            | MountClass::Scratch
            | MountClass::Tree
            | MountClass::GitDir
            | MountClass::Probe => self.lose(task, reason, Some(path)),
        }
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
    let events = in_number_order(events.collect());
    r.plan_owners(&events);
    for e in events {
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
