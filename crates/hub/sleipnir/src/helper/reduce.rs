//! The reducer (docs/develop/sleipnir.md, "The reducer"): njosn's events in, the recording out. Pure: it reads no file
//! and asks no process. What it needs from the stage (the mounts, the units, the compile units) is in [`Tables`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use forseti::recorded::{Outcome, Recorded, TraceTables};

/// What a compile unit may read: the tree-relative files that its dep-info and package list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompileSpec {
    pub lines: Vec<String>,
}

/// Everything about the stage that the reducer reads a path or a task against.
#[derive(Clone, Debug, Default)]
pub struct Tables {
    /// The job's mounts, each with its class.
    pub mounts: njosn::MountTable,
    /// The program of a unit (a test binary, an extracted tool) to the unit's name.
    pub exec_units: BTreeMap<PathBuf, String>,
    /// A compile unit's hash to what it may read.
    pub compile_units: BTreeMap<String, CompileSpec>,
    /// A unit to the compile units that it links (a wider closure is safe).
    pub edges: BTreeMap<String, Vec<String>>,
    /// The preset's patterns for naming a compile unit from a task.
    pub trace: TraceTables,
    /// Output paths that the stage names as inputs (so a read of one is not stale).
    pub outputs_named: BTreeSet<PathBuf>,
}

/// The recording of one stage, from its events in order.
pub fn reduce(_events: impl Iterator<Item = njosn::Event>, _t: &Tables) -> Recorded {
    Recorded {
        outcome: Outcome::Complete,
        stage_wide: vec![],
        units: BTreeMap::new(),
        compile: BTreeMap::new(),
        facts: BTreeMap::new(),
        counts: BTreeMap::new(),
        aborted: 0,
        answer_ns: vec![],
    }
}

#[cfg(test)]
mod tests {
    mod rk;
}
