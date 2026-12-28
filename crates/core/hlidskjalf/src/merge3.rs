//! The three-way merge of a text, and the settling of its conflicts (docs/develop/text.md, "Compare and merge").
//!
//! [`merge3`] diffs the base against each side ([`crate::compare::compare`]) and walks the base. A stretch that neither
//! side changed is `Same`. A stretch only one side changed, or both changed to the same text, is `Clean`. Changes that
//! overlap or touch and differ form a `Conflict`; the result then holds git's diff3 markers (`<<<<<<< ours`, the base
//! after `||||||| base`, `=======`, `>>>>>>> theirs`). After that the markers are text in a document: [`conflicts`]
//! finds each region by its markers in the text as it is now, and [`take`] gives the one edit that settles one.

use std::ops::Range;

use crate::compare::{Hunk, WORK, compare_within};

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
    /// No side changed it.
    Same { base: Range<usize> },
    /// One side changed it, or both made the same change.
    Clean {
        from: Side,
        base: Range<usize>,
        ours: Range<usize>,
        theirs: Range<usize>,
    },
    /// Both sides changed it, differently.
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
    /// A comparison came to its bound ([`crate::compare::WORK`]): a conflict may have lines that nobody changed, or that
    /// only one side did. A clean region is still right.
    pub coarse: bool,
}

const OURS: &str = "<<<<<<<";
const BASE: &str = "|||||||";
const MID: &str = "=======";
const THEIRS: &str = ">>>>>>>";

fn lines(s: &str) -> Vec<&str> {
    s.split_inclusive('\n').collect()
}

/// Lines of a part of a conflict: the last gets a newline, as a marker follows it on a line of its own.
fn push_lines(out: &mut String, ls: &[&str]) {
    for l in ls {
        out.push_str(l);
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

/// How many lines a hunk adds (negative: removes).
fn delta(h: &Hunk) -> isize {
    h.b.len() as isize - h.a.len() as isize
}

/// Merges OURS and THEIRS over BASE.
pub fn merge3(base: &str, ours: &str, theirs: &str) -> Merge3 {
    merge3_within(base, ours, theirs, WORK)
}

/// [`merge3`] with at most WORK steps for each of the two comparisons.
pub fn merge3_within(base: &str, ours: &str, theirs: &str, work: u64) -> Merge3 {
    let (bl, ol, tl) = (lines(base), lines(ours), lines(theirs));
    let (to_ours, to_theirs) = (
        compare_within(base, ours, work),
        compare_within(base, theirs, work),
    );
    let (ho, ht) = (to_ours.hunks, to_theirs.hunks);
    let mut regions = Vec::new();
    let mut result = String::new();
    // the cursors: the next base line, and the same place in each side
    let (mut at, mut oc, mut tc) = (0usize, 0usize, 0usize);
    let (mut i, mut j) = (0usize, 0usize);
    while i < ho.len() || j < ht.len() {
        let start = match (ho.get(i), ht.get(j)) {
            (Some(a), Some(b)) => a.a.start.min(b.a.start),
            (Some(a), None) => a.a.start,
            (None, Some(b)) => b.a.start,
            (None, None) => break,
        };
        if start > at {
            regions.push(Region::Same { base: at..start });
            push_lines_plain(&mut result, &bl[at..start]);
            oc += start - at;
            tc += start - at;
        }
        // the cluster: every hunk that starts inside it or touches its end
        let mut end = start;
        let (i0, j0) = (i, j);
        loop {
            let mut grew = false;
            while let Some(h) = ho.get(i).filter(|h| h.a.start <= end) {
                end = end.max(h.a.end);
                i += 1;
                grew = true;
            }
            while let Some(h) = ht.get(j).filter(|h| h.a.start <= end) {
                end = end.max(h.a.end);
                j += 1;
                grew = true;
            }
            if !grew {
                break;
            }
        }
        let span = end - start;
        let o_len = span.saturating_add_signed(ho[i0..i].iter().map(delta).sum());
        let t_len = span.saturating_add_signed(ht[j0..j].iter().map(delta).sum());
        let (o_range, t_range, b_range) = (oc..oc + o_len, tc..tc + t_len, start..end);
        let region = if j0 == j {
            Region::Clean {
                from: Side::Ours,
                base: b_range.clone(),
                ours: o_range.clone(),
                theirs: t_range.clone(),
            }
        } else if i0 == i {
            Region::Clean {
                from: Side::Theirs,
                base: b_range.clone(),
                ours: o_range.clone(),
                theirs: t_range.clone(),
            }
        } else if ol[o_range.clone()] == tl[t_range.clone()] {
            Region::Clean {
                from: Side::Both,
                base: b_range.clone(),
                ours: o_range.clone(),
                theirs: t_range.clone(),
            }
        } else {
            Region::Conflict {
                base: b_range.clone(),
                ours: o_range.clone(),
                theirs: t_range.clone(),
            }
        };
        match &region {
            Region::Clean {
                from: Side::Theirs, ..
            } => push_lines_plain(&mut result, &tl[t_range.clone()]),
            Region::Clean { .. } => push_lines_plain(&mut result, &ol[o_range.clone()]),
            _ => {
                result.push_str(OURS);
                result.push_str(" ours\n");
                push_lines(&mut result, &ol[o_range.clone()]);
                result.push_str(BASE);
                result.push_str(" base\n");
                push_lines(&mut result, &bl[b_range.clone()]);
                result.push_str(MID);
                result.push('\n');
                push_lines(&mut result, &tl[t_range.clone()]);
                result.push_str(THEIRS);
                result.push_str(" theirs\n");
            }
        }
        regions.push(region);
        at = end;
        oc += o_len;
        tc += t_len;
    }
    if at < bl.len() {
        regions.push(Region::Same { base: at..bl.len() });
        push_lines_plain(&mut result, &bl[at..]);
    }
    Merge3 {
        regions,
        result,
        coarse: to_ours.coarse || to_theirs.coarse,
    }
}

/// Lines appended as they are (the last may have no newline).
fn push_lines_plain(out: &mut String, ls: &[&str]) {
    for l in ls {
        out.push_str(l);
    }
}

/// A marker region found in a text.
struct Found {
    range: Range<usize>,
    ours: String,
    theirs: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Ours,
    Base,
    Theirs,
}

/// Each complete marker region of TEXT, in order: `<<<<<<<`, an optional `|||||||`, `=======`, `>>>>>>>`, each at the
/// start of a line. A region with no end is not one.
fn find(text: &str) -> Vec<Found> {
    let mut out = Vec::new();
    let mut open: Option<(usize, Stage, String, String)> = None;
    let mut pos = 0usize;
    for line in text.split_inclusive('\n') {
        let n = line.chars().count();
        open = match open.take() {
            None if line.starts_with(OURS) => {
                Some((pos, Stage::Ours, String::new(), String::new()))
            }
            None => None,
            Some((s, Stage::Ours, o, t)) if line.starts_with(BASE) => Some((s, Stage::Base, o, t)),
            Some((s, Stage::Ours | Stage::Base, o, t)) if line.starts_with(MID) => {
                Some((s, Stage::Theirs, o, t))
            }
            Some((s, Stage::Theirs, o, t)) if line.starts_with(THEIRS) => {
                out.push(Found {
                    range: s..pos + n,
                    ours: o,
                    theirs: t,
                });
                None
            }
            Some((s, Stage::Ours, mut o, t)) => {
                o.push_str(line);
                Some((s, Stage::Ours, o, t))
            }
            Some((s, Stage::Base, o, t)) => Some((s, Stage::Base, o, t)),
            Some((s, Stage::Theirs, o, mut t)) => {
                t.push_str(line);
                Some((s, Stage::Theirs, o, t))
            }
        };
        pos += n;
    }
    out
}

/// The char ranges of the marker regions in TEXT as it is now (a hand edit moves them or ends them).
pub fn conflicts(text: &str) -> Vec<Range<usize>> {
    find(text).into_iter().map(|f| f.range).collect()
}

/// The edit that settles conflict N of TEXT with SIDE: the region of markers becomes ours, theirs or both. A
/// conflict that has no markers now is refused.
pub fn take(text: &str, n: usize, side: Side) -> villa::Result<vefr::Edit> {
    let Some(f) = find(text).into_iter().nth(n) else {
        return Err(villa::Error::refused(
            "That conflict has no markers in the text any more.",
        ));
    };
    let ins = match side {
        Side::Ours => f.ours,
        Side::Theirs => f.theirs,
        Side::Both => f.ours + &f.theirs,
    };
    Ok(vefr::Edit {
        at: f.range.start,
        del: f.range.end - f.range.start,
        ins,
    })
}
