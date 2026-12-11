//! A set of text edits over one file: byte ranges that do not overlap, applied in one pass.

use std::ops::Range;
use std::path::PathBuf;

/// Replace the bytes RANGE of FILE with TEXT.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub file: PathBuf,
    pub range: Range<usize>,
    pub text: String,
}

/// BEFORE with EDITS applied, and for each edit (in the order given) where its new text lies in the result. `None`: the
/// edit was left out because it overlaps an earlier one (the next round gives it again) or does not fit the text.
pub fn render(before: &str, edits: &[&Edit]) -> (String, Vec<Option<Range<usize>>>) {
    let mut order: Vec<usize> = (0..edits.len()).collect();
    order.sort_by_key(|&i| (edits[i].range.start, edits[i].range.end));
    let mut placed = vec![None; edits.len()];
    let mut out = String::with_capacity(before.len());
    let mut pos = 0;
    for i in order {
        let e = edits[i];
        let (start, end) = (e.range.start, e.range.end);
        if start < pos
            || end < start
            || end > before.len()
            || !before.is_char_boundary(start)
            || !before.is_char_boundary(end)
        {
            continue;
        }
        out.push_str(&before[pos..start]);
        let new_start = out.len();
        out.push_str(&e.text);
        placed[i] = Some(new_start..out.len());
        pos = end;
    }
    out.push_str(&before[pos..]);
    (out, placed)
}
