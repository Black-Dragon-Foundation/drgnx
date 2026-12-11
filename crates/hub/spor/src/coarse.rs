//! Coarse merges: a file above `merge.coarse-above`, or one the hub's merge budget cannot hold, is judged by lines.
//!
//! The line judgement is a three-way merge (diff3): the changes of each side against the common text are hunks of lines;
//! hunks that overlap or touch are one cluster; a cluster only one side changed, or that both changed to the same text, is
//! no conflict; any other cluster is a conflict. This is what `git merge-file` counts as a conflict. The text itself is
//! always the Eg-walker's (by chars); the lines only decide where the merge has a conflict.

use std::ops::Range;

use similar::{Algorithm, DiffOp, capture_diff_slices};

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
pub fn merge_mode(file_bytes: u64, coarse_above: u64, b: &MergeBudget) -> MergeMode {
    if file_bytes > coarse_above {
        return MergeMode::Lines(CoarseWhy::AboveSetting {
            setting: coarse_above,
        });
    }
    if file_bytes.saturating_mul(b.factor) > b.bytes {
        return MergeMode::Lines(CoarseWhy::AboveBudget {
            allowed: b.bytes / b.factor.max(1),
        });
    }
    MergeMode::Chars
}

/// One side's change: the lines `old` of the common text are replaced by the lines `new` of the side.
struct Hunk {
    old: Range<usize>,
    new: Range<usize>,
}

fn lines(s: &str) -> Vec<&str> {
    s.split_inclusive('\n').collect()
}

fn hunks(base: &[&str], side: &[&str]) -> Vec<Hunk> {
    capture_diff_slices(Algorithm::Myers, base, side)
        .into_iter()
        .filter_map(|op| match op {
            DiffOp::Equal { .. } => None,
            DiffOp::Delete {
                old_index,
                old_len,
                new_index,
            } => Some(Hunk {
                old: old_index..old_index + old_len,
                new: new_index..new_index,
            }),
            DiffOp::Insert {
                old_index,
                new_index,
                new_len,
            } => Some(Hunk {
                old: old_index..old_index,
                new: new_index..new_index + new_len,
            }),
            DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => Some(Hunk {
                old: old_index..old_index + old_len,
                new: new_index..new_index + new_len,
            }),
        })
        .collect()
}

/// The lines of `side` that stand for the lines `lo..hi` of the common text, where `hs` are the side's hunks inside.
fn side_lines<'a>(
    base: &[&'a str],
    side: &[&'a str],
    hs: &[&Hunk],
    lo: usize,
    hi: usize,
) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut at = lo;
    for h in hs {
        out.extend_from_slice(&base[at..h.old.start.max(at)]);
        out.extend_from_slice(&side[h.new.clone()]);
        at = h.old.end.max(at);
    }
    out.extend_from_slice(&base[at..hi.max(at)]);
    out
}

/// One cluster of lines of the common text that one side or both changed: the lines, and what each side has there (none:
/// that side left them).
struct Cluster<'a> {
    lines: Range<usize>,
    mine: Option<Vec<&'a str>>,
    theirs: Option<Vec<&'a str>>,
}

/// The clusters of overlapping or touching hunks of the two sides, in order.
fn clusters<'a>(bl: &[&'a str], al: &[&'a str], cl: &[&'a str]) -> Vec<Cluster<'a>> {
    let (ha, hb) = (hunks(bl, al), hunks(bl, cl));
    let mut all: Vec<(bool, &Hunk)> = ha.iter().map(|h| (true, h)).collect();
    all.extend(hb.iter().map(|h| (false, h)));
    all.sort_by_key(|(from_a, h)| (h.old.start, h.old.end, !*from_a));
    let mut out = Vec::new();
    let mut i = 0;
    while i < all.len() {
        let lo = all[i].1.old.start;
        let mut hi = all[i].1.old.end;
        let mut j = i + 1;
        while j < all.len() && all[j].1.old.start <= hi {
            hi = hi.max(all[j].1.old.end);
            j += 1;
        }
        let mine: Vec<&Hunk> = all[i..j].iter().filter(|x| x.0).map(|x| x.1).collect();
        let theirs: Vec<&Hunk> = all[i..j].iter().filter(|x| !x.0).map(|x| x.1).collect();
        out.push(Cluster {
            lines: lo..hi,
            mine: (!mine.is_empty()).then(|| side_lines(bl, al, &mine, lo, hi)),
            theirs: (!theirs.is_empty()).then(|| side_lines(bl, cl, &theirs, lo, hi)),
        });
        i = j;
    }
    out
}

/// The clusters of lines (of the common text) that both sides changed, and changed to different text.
pub fn conflict_clusters(base: &str, a: &str, b: &str) -> Vec<Range<usize>> {
    let (bl, al, cl) = (lines(base), lines(a), lines(b));
    clusters(&bl, &al, &cl)
        .into_iter()
        .filter(|c| matches!((&c.mine, &c.theirs), (Some(m), Some(t)) if m != t))
        .map(|c| c.lines)
        .collect()
}

/// The line merge of `a` and `b` from `base` when it has no conflict: each side's changes, a change both made once. None
/// when the sides changed the same lines to different text.
pub fn merge_clean(base: &str, a: &str, b: &str) -> Option<String> {
    let (bl, al, cl) = (lines(base), lines(a), lines(b));
    let mut out = String::new();
    let mut at = 0;
    for c in clusters(&bl, &al, &cl) {
        out.extend(bl[at..c.lines.start.max(at)].iter().copied());
        let text = match (c.mine, c.theirs) {
            (Some(m), Some(t)) if m == t => m,
            (Some(_), Some(_)) => return None,
            (Some(m), None) => m,
            (None, Some(t)) => t,
            (None, None) => Vec::new(),
        };
        out.extend(text);
        at = c.lines.end.max(at);
    }
    out.extend(bl[at..].iter().copied());
    Some(out)
}

/// The conflicts the line merge of `a` and `b` from `base` has (git merge-file's count).
pub fn line_conflicts(base: &str, a: &str, b: &str) -> usize {
    conflict_clusters(base, a, b).len()
}

/// The text of `side` for the lines `lo..hi` of `base`: those lines with the side's changes in them.
pub fn cluster_text(base: &str, side: &str, lo: usize, hi: usize) -> String {
    let (bl, sl) = (lines(base), lines(side));
    let hs = hunks(&bl, &sl);
    let inside: Vec<&Hunk> = hs
        .iter()
        .filter(|h| h.old.start >= lo && h.old.end <= hi)
        .collect();
    side_lines(&bl, &sl, &inside, lo.min(bl.len()), hi.min(bl.len())).concat()
}

/// The char offset of the start of each line of `text`, and its end as the last.
pub fn line_starts(text: &str) -> Vec<usize> {
    let mut out = vec![0];
    let mut n = 0;
    for l in text.split_inclusive('\n') {
        n += l.chars().count();
        out.push(n);
    }
    out
}
