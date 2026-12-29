//! The recording vocabulary of recorded keys: what a traced stage read, what the recorder lost, and the manifest entries
//! the hub stores, with the hub's functions on them (entries, `TreeIndex::holds`, the fixed part). One vocabulary serves
//! the runner and the hub, so `njosn` depends on this crate.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Why a recording is not complete. Rule 0: if the recorder cannot see, resolve or attribute a read, the unit (or the
/// stage) is incomplete with one of these.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum LossReason {
    /// A call through a foreign ABI (`int 0x80`, x32).
    ForeignAbi,
    /// A task in a mount view that the recorder cannot resolve.
    ForeignView,
    /// A path that could not be read or resolved (not UTF-8, too long, a symlink loop).
    UnreadPath,
    /// A task whose pid is not visible to the recorder.
    PidInvisible,
    /// The job changed the tree (a new symlink, a rename or `rmdir` of a listed directory, a mount).
    TreeChanged,
    /// A read under `.git`.
    GitDir,
    /// A read of an output the job did not write and the stage does not name.
    StaleOutput,
    /// A read of a path outside every known mount.
    Escape,
    /// Data that passes from one unit to another.
    CrossUnit,
    /// A connection outside loopback and `AF_UNIX`.
    Network,
    /// A compile unit whose reads are not all in its listed lines.
    UnauditedCompile,
    /// A second listener that the recorder refused.
    ListenerRefused,
    /// The recorder's writer failed.
    Writer,
    /// The recording was stopped before the end.
    Stopped,
    /// A queue was full.
    Overflow,
    /// The recorder process ended.
    RecorderGone,
    /// A key fact of the machine differs between the lookup before the job and the end of the job.
    FactsChanged,
}

impl LossReason {
    /// Whether no run can ever make this loss go away: the unit's tasks live in a mount view that the recorder cannot
    /// resolve (a sandbox unit). Its pass is then kept by the whole tree id, never by a manifest (the user's decision).
    pub fn never_recordable(self) -> bool {
        matches!(self, LossReason::ForeignView)
    }

    /// Whether this loss, made by a task of no unit, keeps every unit of the stage from its record (design 15.3, the
    /// closed list of real holes). A stale output and an unaudited compile only ever name one unit's input (the reducer
    /// gives them to a unit, and the compile verdicts carry the rest), so they stop no other unit. Every other reason is
    /// a hole that no unit's key can hold. A new reason must take a side here: there is no default arm.
    pub fn stage_wide(self) -> bool {
        match self {
            LossReason::StaleOutput | LossReason::UnauditedCompile => false,
            LossReason::ForeignAbi
            | LossReason::ForeignView
            | LossReason::UnreadPath
            | LossReason::PidInvisible
            | LossReason::TreeChanged
            | LossReason::GitDir
            | LossReason::Escape
            | LossReason::CrossUnit
            | LossReason::Network
            | LossReason::ListenerRefused
            | LossReason::Writer
            | LossReason::Stopped
            | LossReason::Overflow
            | LossReason::RecorderGone
            | LossReason::FactsChanged => true,
        }
    }
}

/// One loss: the reason and, when known, the path.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Loss {
    pub reason: LossReason,
    pub path: Option<String>,
}

/// Why a stage was not traced at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum NoTraceReason {
    /// The runner could not hand the listener over.
    NoHandoff,
    /// The shim could not connect to the helper's socket: the errno of the `connect` (13: the container's SELinux type
    /// may not connect to the helper's socket).
    NoConnect(i32),
    /// The runner has no access to the facility.
    NoAccess,
    /// The job has network or keys.
    NetOrKeys,
    /// The listing of the runner differs from the hub's listing.
    ListingMismatch,
    /// The listing has no modes (the old format).
    OldListing,
}

/// The outcome of one stage's recording.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Complete,
    Incomplete(Vec<Loss>),
    Untraced(NoTraceReason),
}

/// One manifest entry: what a unit read and the identity of it in the listing.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Entry {
    File {
        path: String,
        mode: u32,
        blob: String,
    },
    Dir {
        path: String,
        digest: String,
    },
    Absent {
        path: String,
    },
    IsDir {
        path: String,
    },
}

/// How a path was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ReadKind {
    Content,
    Stat,
    List,
    /// An open as a base, or a stat of a directory (recorded keys Q1).
    Exists,
}

/// One read of a tree path.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Read {
    /// Relative to the tree.
    pub path: String,
    pub kind: ReadKind,
}

/// What one unit read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitReads {
    pub reads: Vec<Read>,
    /// The hashes of the compile units in the unit's closure.
    pub compile: Vec<String>,
    pub losses: Vec<Loss>,
    pub aborted: u64,
}

/// The audit verdict of a compile unit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Verdict {
    Trusted,
    Untrusted { path: String },
    NotRun,
}

/// One compile unit of the build step.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompileUnit {
    pub lines: Vec<String>,
    pub verdict: Verdict,
}

/// The recording of one traced stage: the one value that the runner puts in `result.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recorded {
    pub outcome: Outcome,
    pub stage_wide: Vec<Read>,
    pub units: BTreeMap<String, UnitReads>,
    pub compile: BTreeMap<String, CompileUnit>,
    pub facts: BTreeMap<String, String>,
    pub counts: BTreeMap<String, u64>,
    pub aborted: u64,
    /// (upper bound in ns, count).
    pub answer_ns: Vec<(u64, u64)>,
}

/// What a recording says of one passed unit, kept for `jobs reads`: why it has no record, or that it has one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitReport {
    /// Why the unit has no record; empty with `recorded`.
    pub losses: Vec<Loss>,
    /// How many entries its manifest holds (0 without a record).
    pub entries: u64,
    pub aborted: u64,
    /// Whether a manifest was stored.
    pub recorded: bool,
    /// The unit can never be recorded (every loss of it is [`LossReason::never_recordable`]) and it passed: its pass
    /// is the whole-tree pass, green at exactly this tree.
    #[serde(default)]
    pub tree_pass: bool,
}

/// A machine fact that enters the fixed part of a unit's key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Fact {
    Kernel,
    Cpu,
    Memory,
    Gpu,
}

/// The preset's `[trace]` table: the commands and patterns that map a recording to units.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceTables {
    /// A command in the container after the build step; lines `EXE\tUNIT`.
    pub exec_units: Vec<String>,
    /// A command; lines `HASH\tPACKAGE_DIR\tDEPFILE|-\tBUILD_OUTPUT|-`.
    pub compile_units: Vec<String>,
    /// A command; lines `UNIT\tCOMPILE_HASH` (a wider closure is safe).
    pub unit_edges: Vec<String>,
    /// A regex; group 1 is the hash.
    pub compile_from_argv: String,
    /// A regex over an exe path; group 1 is the hash.
    pub build_script_from_exe: String,
    /// A regex over an exe path: only a program that it matches counts as a compile (a rustc). Empty: any program (an old
    /// preset). A caching wrapper (`sccache`) has the compile's argv but runs no compile on a hit, so it must not count.
    #[serde(default)]
    pub compile_exe: String,
    /// Folders at the top of the file system that the preset's tool looks into for its config, in every parent of the
    /// tree. A stat of an absent file there is no escape: the folder is read as a mount of the class `Artifact`.
    #[serde(default)]
    pub probe_roots: Vec<String>,
    /// A regex over build-output lines.
    pub rerun_if_changed: String,
    /// A regex over a process's argv joined by a space.
    pub build_step: String,
}

/// A traced stage's settings: the facts it names and the tables of its preset.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceSpec {
    pub facts: Vec<Fact>,
    pub tables: TraceTables,
}

mod fixed;
pub use fixed::{FixedPart, fixed_part, tables_hash};
mod manifest;
pub use manifest::{TreeIndex, dir_digest, entries};
