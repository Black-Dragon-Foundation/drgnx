//! The edits that turn one text into another: a line diff, then the differing chars of each changed block.

/// One edit: at char `pos`, `del` goes and `ins` comes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Edit {
    pub pos: usize,
    pub del: Vec<char>,
    pub ins: Vec<char>,
}

/// The edits that turn `old` into `new`, last first (each position is valid when the edits apply in this order).
pub(crate) fn char_edits(_old: &[char], _new: &[char]) -> Vec<Edit> {
    Vec::new()
}
