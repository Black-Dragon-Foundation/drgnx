//! The three-way merge of a text (stub).

use std::ops::Range;

/// Which side a clean change came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Ours,
    Theirs,
    Both,
}

/// A stretch of the merge, in lines of each text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Region {
    Same {
        base: Range<usize>,
    },
    Clean {
        from: Side,
        base: Range<usize>,
        ours: Range<usize>,
        theirs: Range<usize>,
    },
    Conflict {
        base: Range<usize>,
        ours: Range<usize>,
        theirs: Range<usize>,
    },
}

/// The merge: its regions and the merged text, with diff3 markers for each conflict.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Merge3 {
    pub regions: Vec<Region>,
    pub result: String,
}

/// Merges OURS and THEIRS over BASE (stub).
pub fn merge3(_base: &str, _ours: &str, _theirs: &str) -> Merge3 {
    Merge3 {
        regions: Vec::new(),
        result: String::new(),
    }
}

/// The char ranges of the marker regions in TEXT (stub).
pub fn conflicts(_text: &str) -> Vec<Range<usize>> {
    vec![0..0]
}

/// The edit that settles conflict N of TEXT with SIDE (stub).
pub fn take(_text: &str, _n: usize, _side: Side) -> villa::Result<vefr::Edit> {
    Ok(vefr::Edit::default())
}
