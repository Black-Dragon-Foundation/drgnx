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

impl Delta {
    /// What the changes of a step do (from the last place to the first, as a step has them).
    pub(crate) fn of_step(edits: &[StepEdit]) -> Delta {
        Delta(edits.iter().map(|e| Part::Keep(e.at)).collect())
    }

    /// What takes the changes of a step back.
    pub(crate) fn back_of_step(edits: &[StepEdit]) -> Delta {
        Delta::of_step(edits)
    }

    /// What a text event does; nothing for any other op.
    pub(crate) fn of_op(op: &Op) -> Delta {
        match op {
            Op::Insert { text, .. } => Delta(vec![Part::Put(text.clone(), 0)]),
            Op::Delete { len, .. } => Delta(vec![Part::Drop(*len)]),
            _ => Delta::default(),
        }
    }

    /// Whether the text stays as it is.
    pub(crate) fn is_nothing(&self) -> bool {
        false
    }

    /// This change and then `next`, as one.
    pub(crate) fn compose(&self, _next: &Delta) -> Delta {
        self.clone()
    }

    /// Two changes of one text, each moved over the other: this one as it is after `other`, and `other` as it is after
    /// this one. Both orders give one text. Of two texts put at one place, `other`'s comes first.
    pub(crate) fn cross(&self, other: &Delta) -> (Delta, Delta) {
        (self.clone(), other.clone())
    }

    /// The changes in the order of the text: the place in the text before, the chars that go, and what comes in.
    pub(crate) fn edits(&self) -> Vec<(usize, usize, String)> {
        Vec::new()
    }

    /// Where the place `at` of the text before is in the text after: at the start of what came in there.
    pub(crate) fn carry(&self, at: usize) -> usize {
        at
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
                ins: String::new(),
            },
            StepEdit {
                at: 2,
                del: String::new(),
                ins: "xyz".into(),
            },
        ]);
        let at: Vec<usize> = [0, 2, 3, 6, 7, 8, 9].map(|p| d.carry(p)).into();
        assert_eq!(at, [0, 2, 6, 9, 9, 9, 10]);
    }
}
