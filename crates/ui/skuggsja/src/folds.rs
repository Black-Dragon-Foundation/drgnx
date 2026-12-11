//! The lines the view's folds hide. The folds are `skjal::View.folds`, the one store; this is the map's derived copy of
//! them as line ranges, merged so that a fold inside another (or one that overlaps it) adds nothing of its own.

use vefr::Buffer;

/// A fold as lines: its head line stays visible, the lines after it up to `last` are hidden.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Hid {
    pub head: usize,
    pub last: usize,
    /// The char where the fold ends (the end of its last hidden line).
    pub to: usize,
}

impl Hid {
    pub(crate) fn hidden(&self) -> usize {
        self.last - self.head
    }
}

/// The folds RANGES (char ranges, each from the end of its head line to the end of its last line) as disjoint line
/// ranges in order. A fold that starts inside an earlier one is part of it; one that reaches further makes it longer.
pub(crate) fn merge(buf: &Buffer, ranges: &[(usize, usize)], nlines: usize) -> Vec<Hid> {
    let last_line = nlines.saturating_sub(1);
    let mut all: Vec<Hid> = ranges
        .iter()
        .filter_map(|&(from, to)| {
            let head = buf.line_of_char(from).min(last_line);
            let last = buf.line_of_char(to).min(last_line);
            (last > head).then_some(Hid { head, last, to })
        })
        .collect();
    all.sort_unstable_by_key(|h| (h.head, std::cmp::Reverse(h.last)));
    let mut out: Vec<Hid> = Vec::with_capacity(all.len());
    for h in all {
        match out.last_mut() {
            Some(prev) if h.head <= prev.last => {
                if h.last > prev.last {
                    prev.last = h.last;
                    prev.to = h.to;
                }
            }
            _ => out.push(h),
        }
    }
    out
}

/// The fold that holds LINE (as its head or one of its hidden lines).
pub(crate) fn cover(hides: &[Hid], line: usize) -> Option<&Hid> {
    let i = hides.partition_point(|h| h.head <= line);
    let h = hides.get(i.checked_sub(1)?)?;
    (line <= h.last).then_some(h)
}

/// How many lines before LINE the folds hide.
pub(crate) fn hidden_before(hides: &[Hid], line: usize) -> usize {
    hides
        .iter()
        .take_while(|h| h.head < line)
        .map(|h| h.hidden().min(line - 1 - h.head))
        .sum()
}
