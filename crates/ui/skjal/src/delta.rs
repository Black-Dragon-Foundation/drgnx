//! A change of a text as one value: from its start, how many chars stay, how many go, what comes in. What follows the last
//! part stays. The undo history is made of these: two changes one after the other are one ([`Delta::compose`]), and two
//! changes of the same text are put one over the other ([`Delta::cross`]), so an undo goes back through what others wrote
//! and leaves it.

use skra::{Op, StepEdit};

#[derive(Clone, PartialEq, Eq, Debug)]
enum Part {
    Keep(usize),
    Drop(usize),
    /// A text that comes in, and its length in chars.
    Put(String, usize),
}

/// A change of a text. No part is empty, no two parts of one kind follow each other, a `Drop` stands before the `Put` at
/// its place, and the last part is no `Keep`: equal changes are equal values.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub(crate) struct Delta(Vec<Part>);

/// Builds a change part by part, in the order of the text.
#[derive(Default)]
struct Build(Vec<Part>);

impl Build {
    fn keep(&mut self, n: usize) {
        match self.0.last_mut() {
            _ if n == 0 => {}
            Some(Part::Keep(m)) => *m += n,
            _ => self.0.push(Part::Keep(n)),
        }
    }

    fn drop(&mut self, n: usize) {
        if n == 0 {
            return;
        }
        let put = match self.0.last() {
            Some(Part::Put(..)) => self.0.pop(),
            _ => None,
        };
        match self.0.last_mut() {
            Some(Part::Drop(m)) => *m += n,
            _ => self.0.push(Part::Drop(n)),
        }
        self.0.extend(put);
    }

    fn put(&mut self, text: &str, n: usize) {
        match self.0.last_mut() {
            _ if n == 0 => {}
            Some(Part::Put(t, m)) => {
                t.push_str(text);
                *m += n;
            }
            _ => self.0.push(Part::Put(text.to_owned(), n)),
        }
    }

    fn done(mut self) -> Delta {
        if matches!(self.0.last(), Some(Part::Keep(_))) {
            self.0.pop();
        }
        Delta(self.0)
    }
}

/// A piece of a part, as a [`Walk`] gives it.
#[derive(Clone, Copy)]
enum Piece<'a> {
    Keep(usize),
    Drop(usize),
    Put(&'a str, usize),
}

/// The parts of a change one after the other, in pieces of any length. After the last part all stays.
struct Walk<'a> {
    parts: std::slice::Iter<'a, Part>,
    now: Option<Piece<'a>>,
}

impl<'a> Walk<'a> {
    fn new(d: &'a Delta) -> Walk<'a> {
        let mut w = Walk {
            parts: d.0.iter(),
            now: None,
        };
        w.next();
        w
    }

    fn next(&mut self) {
        self.now = self.parts.next().map(|p| match p {
            Part::Keep(n) => Piece::Keep(*n),
            Part::Drop(n) => Piece::Drop(*n),
            Part::Put(t, n) => Piece::Put(t, *n),
        });
    }

    /// The first `n` chars of the piece now, which has at least so many; what follows them is the piece now.
    fn take(&mut self, n: usize) -> Piece<'a> {
        let (taken, left) = match self.now {
            None => return Piece::Keep(n),
            Some(Piece::Keep(m)) => (Piece::Keep(n), (m > n).then(|| Piece::Keep(m - n))),
            Some(Piece::Drop(m)) => (Piece::Drop(n), (m > n).then(|| Piece::Drop(m - n))),
            Some(Piece::Put(t, m)) => {
                let at = t.char_indices().nth(n).map_or(t.len(), |(i, _)| i);
                let (a, z) = t.split_at(at);
                (Piece::Put(a, n), (m > n).then(|| Piece::Put(z, m - n)))
            }
        };
        match left {
            None => self.next(),
            left => self.now = left,
        }
        taken
    }

    /// How many chars the piece now has: no bound after the last part.
    fn len(&self) -> usize {
        match self.now {
            None => usize::MAX,
            Some(Piece::Keep(n) | Piece::Drop(n) | Piece::Put(_, n)) => n,
        }
    }
}

impl Delta {
    /// The changes at the places of `edits` (from the last to the first): what goes and what comes in, by `sides`.
    fn of<'a>(edits: &'a [StepEdit], sides: impl Fn(&'a StepEdit) -> (&'a str, &'a str)) -> Delta {
        let mut out = Build::default();
        // the end of the change before, in the text that the places are of
        let mut end = 0;
        for e in edits.iter().rev() {
            let (del, ins) = sides(e);
            out.keep(e.at - end);
            out.drop(del.chars().count());
            out.put(ins, ins.chars().count());
            end = e.at + e.del.chars().count();
        }
        out.done()
    }

    /// What the changes of a step do (from the last place to the first, as a step has them).
    pub(crate) fn of_step(edits: &[StepEdit]) -> Delta {
        Delta::of(edits, |e| (&e.del, &e.ins))
    }

    /// What takes the changes of a step back.
    pub(crate) fn back_of_step(edits: &[StepEdit]) -> Delta {
        // the gaps between the changes are the same in the two texts
        Delta::of(edits, |e| (&e.ins, &e.del))
    }

    /// What a text event does; nothing for any other op.
    pub(crate) fn of_op(op: &Op) -> Delta {
        let mut out = Build::default();
        match op {
            Op::Insert { pos, text, .. } => {
                out.keep(*pos);
                out.put(text, text.chars().count());
            }
            Op::Delete { pos, len, .. } => {
                out.keep(*pos);
                out.drop(*len);
            }
            _ => {}
        }
        out.done()
    }

    /// Whether the text stays as it is.
    pub(crate) fn is_nothing(&self) -> bool {
        self.0.is_empty()
    }

    /// How much memory it takes.
    pub(crate) fn bytes(&self) -> usize {
        let text = |p: &Part| match p {
            Part::Put(t, _) => t.len(),
            _ => 0,
        };
        self.0.len() * size_of::<Part>() + self.0.iter().map(text).sum::<usize>()
    }

    /// This change and then `next`, as one.
    pub(crate) fn compose(&self, next: &Delta) -> Delta {
        let (mut a, mut b, mut out) = (Walk::new(self), Walk::new(next), Build::default());
        loop {
            match (a.now, b.now) {
                (None, None) => return out.done(),
                (Some(Piece::Drop(n)), _) => {
                    out.drop(n);
                    a.next();
                }
                (_, Some(Piece::Put(t, n))) => {
                    out.put(t, n);
                    b.next();
                }
                _ => {
                    let n = a.len().min(b.len());
                    match (a.take(n), b.take(n)) {
                        // what came in and goes again was never there
                        (Piece::Put(..), Piece::Drop(_)) => {}
                        (Piece::Put(t, n), _) => out.put(t, n),
                        (_, Piece::Drop(n)) => out.drop(n),
                        _ => out.keep(n),
                    }
                }
            }
        }
    }

    /// Two changes of one text, each moved over the other: this one as it is after `other`, and `other` as it is after
    /// this one. Both orders give one text. Of two texts put at one place, `other`'s comes first.
    pub(crate) fn cross(&self, other: &Delta) -> (Delta, Delta) {
        let (mut a, mut b) = (Walk::new(self), Walk::new(other));
        let (mut mine, mut theirs) = (Build::default(), Build::default());
        loop {
            match (a.now, b.now) {
                (None, None) => return (mine.done(), theirs.done()),
                (_, Some(Piece::Put(t, n))) => {
                    mine.keep(n);
                    theirs.put(t, n);
                    b.next();
                }
                (Some(Piece::Put(t, n)), _) => {
                    mine.put(t, n);
                    theirs.keep(n);
                    a.next();
                }
                _ => {
                    let n = a.len().min(b.len());
                    match (a.take(n), b.take(n)) {
                        (Piece::Drop(_), Piece::Drop(_)) => {}
                        (Piece::Drop(n), _) => mine.drop(n),
                        (_, Piece::Drop(n)) => theirs.drop(n),
                        _ => {
                            mine.keep(n);
                            theirs.keep(n);
                        }
                    }
                }
            }
        }
    }

    /// The changes in the order of the text: the place in the text before, the chars that go, and what comes in.
    pub(crate) fn edits(&self) -> Vec<(usize, usize, String)> {
        let mut out: Vec<(usize, usize, String)> = Vec::new();
        let mut at = 0;
        for p in &self.0 {
            match p {
                Part::Keep(n) => at += n,
                Part::Drop(n) => {
                    out.push((at, *n, String::new()));
                    at += n;
                }
                Part::Put(t, _) => match out.last_mut() {
                    Some((from, del, ins)) if *from + *del == at && ins.is_empty() => {
                        ins.clone_from(t);
                    }
                    _ => out.push((at, 0, t.clone())),
                },
            }
        }
        out
    }

    /// The texts that come in, in the order of the text: the place in the text after, the text and its chars.
    pub(crate) fn puts(&self) -> impl Iterator<Item = (usize, &str, usize)> {
        let mut at = 0;
        self.0.iter().filter_map(move |p| match p {
            Part::Keep(n) => {
                at += n;
                None
            }
            Part::Drop(_) => None,
            Part::Put(t, n) => {
                at += n;
                Some((at - n, t.as_str(), *n))
            }
        })
    }

    /// Where the place `at` of the text before is in the text after: at the start of what came in there.
    pub(crate) fn carry(&self, at: usize) -> usize {
        let (mut old, mut new) = (0, 0);
        for p in &self.0 {
            if at <= old {
                break;
            }
            match p {
                Part::Keep(n) => {
                    let n = (*n).min(at - old);
                    old += n;
                    new += n;
                }
                Part::Drop(n) => old += n,
                Part::Put(_, n) => new += n,
            }
        }
        new + at.saturating_sub(old)
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: property (P) against a plain string.

    use proptest::prelude::*;

    use super::*;

    /// A change of a text of `len` chars: some of (stay, go, come in).
    fn change(len: usize) -> impl Strategy<Value = Vec<StepEdit>> {
        proptest::collection::vec((0usize..6, 0usize..4, "[a-zé中]{0,3}"), 0..5).prop_map(
            move |parts| {
                let (mut at, mut out) = (0, Vec::new());
                for (gap, del, ins) in parts {
                    at += gap;
                    let del = del.min(len.saturating_sub(at));
                    if at > len || (del == 0 && ins.is_empty()) {
                        continue;
                    }
                    out.push((at, del, ins));
                    at += del + 1;
                }
                out.into_iter()
                    .rev()
                    .map(|(at, del, ins)| StepEdit {
                        at,
                        del: "?".repeat(del),
                        ins,
                        secret: (false, false),
                    })
                    .collect()
            },
        )
    }

    /// The changes with the text they take, as a step of `text` has them.
    fn on(text: &str, mut edits: Vec<StepEdit>) -> Vec<StepEdit> {
        for e in &mut edits {
            e.del = text.chars().skip(e.at).take(e.del.len()).collect();
        }
        edits
    }

    fn apply(text: &str, d: &Delta) -> String {
        let mut chars: Vec<char> = text.chars().collect();
        for (at, del, ins) in d.edits().into_iter().rev() {
            chars.splice(at..at + del, ins.chars());
        }
        chars.into_iter().collect()
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2_000))]

        #[test]
        fn a_step_and_its_way_back_and_two_steps_as_one(
            text in "[a-zé中]{0,12}",
            a in change(12),
            b in change(24),
        ) {
            let len = text.chars().count();
            let fits = |mut v: Vec<StepEdit>, len: usize| {
                v.retain(|e| e.at + e.del.len() <= len);
                v
            };
            let a = on(&text, fits(a, len));
            let mut after: Vec<char> = text.chars().collect();
            for e in &a {
                after.splice(e.at..e.at + e.del.chars().count(), e.ins.chars());
            }
            let after: String = after.into_iter().collect();
            let (go, back) = (Delta::of_step(&a), Delta::back_of_step(&a));
            prop_assert_eq!(&apply(&text, &go), &after);
            prop_assert_eq!(&apply(&after, &back), &text);
            let b = Delta::of_step(&on(&after, fits(b, after.chars().count())));
            let both = go.compose(&b);
            prop_assert_eq!(apply(&text, &both), apply(&after, &b));
            // there and back again changes nothing, and says so when no text went and came back
            prop_assert_eq!(apply(&text, &go.compose(&back)), text.clone());
            if a.iter().all(|e| e.del.is_empty()) {
                prop_assert!(go.compose(&back).is_nothing());
            }
        }

        #[test]
        fn two_changes_of_one_text_give_one_text_in_both_orders(
            text in "[a-zé中]{12}",
            a in change(12),
            b in change(12),
        ) {
            let (a, b) = (Delta::of_step(&on(&text, a)), Delta::of_step(&on(&text, b)));
            let (a2, b2) = a.cross(&b);
            prop_assert_eq!(
                apply(&apply(&text, &a), &b2),
                apply(&apply(&text, &b), &a2)
            );
        }
    }

    #[test]
    fn a_place_goes_with_its_text() {
        let d = Delta::of_step(&[
            StepEdit {
                at: 6,
                del: "gh".into(),
                ..StepEdit::default()
            },
            StepEdit {
                at: 2,
                ins: "xyz".into(),
                ..StepEdit::default()
            },
        ]);
        let at: Vec<usize> = [0, 2, 3, 6, 7, 8, 9].map(|p| d.carry(p)).into();
        assert_eq!(at, [0, 2, 6, 9, 9, 9, 10]);
    }
}
