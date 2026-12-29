//! The list as a person reads it: what was typed in one place is one row, and what was undone says so. An undo is no row
//! of its own.

use std::ops::Range;

use skra::Made;

use super::{Change, Scope, Timeline, chars};
use crate::delta::Delta;

/// One row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    /// These changes, which follow each other.
    Changes(Range<usize>),
    /// The mark with this number.
    Mark(usize),
    /// The gap with this number.
    Gap(usize),
}

/// How much text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Amount {
    pub chars: usize,
    /// The lines that have some of it.
    pub lines: usize,
}

/// What a row did, as one change.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Did {
    pub put: Amount,
    pub took: Amount,
    /// The texts that came in, and those that went, one under the other.
    pub came: String,
    pub went: String,
}

impl Timeline {
    /// The rows, the newest first; with a scope, only the changes that touched it, and of the marks with no such change
    /// between them the newest one.
    pub fn rows(&self, scope: Option<&Scope>) -> Vec<Row> {
        let mut out: Vec<Row> = Vec::new();
        let first = scope.map_or(0, |_| self.reach());
        for at in (first..=self.changes.len()).rev() {
            self.moments(at, scope.is_some(), &mut out);
            let Some(i) = at.checked_sub(1).filter(|i| *i >= first) else {
                break;
            };
            let change = &self.changes[i];
            if change.undoes.is_some() || scope.is_some_and(|s| !s.has(i)) {
                continue;
            }
            match out.last_mut() {
                Some(Row::Changes(run)) if run.start == at && joins(change, &self.changes[at]) => {
                    run.start = i;
                }
                _ => out.push(Row::Changes(i..at)),
            }
        }
        out
    }

    /// The marks and the gaps at one place, the newest first.
    fn moments(&self, at: usize, one: bool, out: &mut Vec<Row>) {
        let marks = self.marks.iter().enumerate().filter(|(_, m)| m.at == at);
        let gaps = self.gaps.iter().enumerate().filter(|(_, g)| g.at == at);
        let mut here: Vec<(u64, Row)> = gaps
            .map(|(i, g)| (g.to_ms, Row::Gap(i)))
            .chain(marks.map(|(i, m)| (m.time_ms, Row::Mark(i))))
            .collect();
        here.sort_by_key(|(time, _)| std::cmp::Reverse(*time));
        for (_, row) in here {
            let marks = matches!((&row, out.last()), (Row::Mark(_), Some(Row::Mark(_))));
            if !(one && marks) {
                out.push(row);
            }
        }
    }

    /// What the changes `run`, which follow each other, did together.
    pub fn did(&self, run: &Range<usize>) -> Did {
        let (mut go, mut back) = (Delta::default(), Delta::default());
        for c in &self.changes[run.clone()] {
            go = go.compose(&Delta::of_step(&c.edits));
            back = Delta::back_of_step(&c.edits).compose(&back);
        }
        let texts = |d: &Delta| {
            let (mut all, mut of) = (String::new(), Amount::default());
            for (_, text, n) in d.puts() {
                of.chars += n;
                of.lines += text.lines().count().max(1);
                if !all.is_empty() && !all.ends_with('\n') {
                    all.push('\n');
                }
                all.push_str(text);
            }
            (all, of)
        };
        let ((came, put), (went, took)) = (texts(&go), texts(&back));
        Did {
            put,
            took,
            came,
            went,
        }
    }
}

/// A program's one edit comes as one event for what goes and one for what comes.
const ONE_CALL_MS: u64 = 1_000;

/// Whether the change `b` right after `a` goes on with it: the same person types on in one place, or one call of a program
/// made both.
fn joins(a: &Change, b: &Change) -> bool {
    if a.user != b.user || a.undone != b.undone {
        return false;
    }
    if !a.user {
        return a.writer == b.writer
            && a.made == Made::Other
            && b.made == Made::Other
            && b.time_ms.saturating_sub(a.time_ms) <= ONE_CALL_MS;
    }
    if a.head == b.head {
        return true;
    }
    let typing = |c: &Change| matches!(c.made, Made::Typed | Made::Deleted);
    let ([x], [y]) = (a.edits.as_slice(), b.edits.as_slice()) else {
        return false;
    };
    typing(a) && a.made == b.made && y.at <= x.at + chars(&x.ins) && y.at + chars(&y.del) >= x.at
}
