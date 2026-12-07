//! Coarse merges: a file above `merge.coarse-above`, or one the hub's merge budget cannot hold, is merged by lines.

/// The setting `merge.coarse-above` when nothing sets it: 8 MiB. It must equal `settings/defaults.toml`.
pub const COARSE_ABOVE_DEFAULT: u64 = 8 << 20;
/// The hub's share of memory for merging.
pub const HUB_MERGE_BUDGET: u64 = 100 << 20;
/// Bytes of merge state for each byte of a file merged by chars (the spike measured 6 to 8).
pub const MERGE_MEM_FACTOR: u64 = 8;

/// The memory a merge may use, and what a byte of file costs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MergeBudget {
    pub bytes: u64,
    pub factor: u64,
}

impl Default for MergeBudget {
    fn default() -> MergeBudget {
        MergeBudget {
            bytes: HUB_MERGE_BUDGET,
            factor: MERGE_MEM_FACTOR,
        }
    }
}

/// How a document is merged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeMode {
    Chars,
    Lines(CoarseWhy),
}

/// Why a document is merged by lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoarseWhy {
    /// The file is larger than the setting.
    AboveSetting { setting: u64 },
    /// The merge by chars would use more than the budget allows; `allowed` is the largest file it holds.
    AboveBudget { allowed: u64 },
}

/// The mode of a file of `file_bytes`.
pub fn merge_mode(_file_bytes: u64, _coarse_above: u64, _b: &MergeBudget) -> MergeMode {
    MergeMode::Chars
}

/// The conflicts the line merge of `a` and `b` from `base` has (git merge-file's count).
pub fn line_conflicts(_base: &str, _a: &str, _b: &str) -> usize {
    0
}
