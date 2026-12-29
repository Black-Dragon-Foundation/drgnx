//! The differences of two texts, with places that are right in both.
//!
//! `similar` (2.7) tidies the operations of a diff before it gives them. When it moves an insertion over a deletion, it
//! does not correct the place of either one in the other text: `a b` to `b b a` puts the insertion one line too late. An
//! edit made from such a place lands in the wrong lines. The order of the operations, their lengths and their own lines are
//! right, so [`placed`] counts the places again. Every reader of a place takes the operations from here.
//!
//! test-pattern: [P] over texts that share most of their lines.

use similar::udiff::UnifiedDiffHunk;
use similar::{Algorithm, DiffOp, DiffTag, TextDiff, group_diff_ops};
use std::time::Duration;

/// OPS, all the operations of one diff in order, each with its place in both texts.
pub fn placed(ops: &[DiffOp]) -> Vec<DiffOp> {
    let (mut old_at, mut new_at) = (0, 0);
    ops.iter()
        .map(|op| {
            let (tag, old, new) = op.as_tag_tuple();
            let (old_index, new_index) = (old_at, new_at);
            let (old_len, new_len) = (old.len(), new.len());
            old_at += old_len;
            new_at += new_len;
            match tag {
                DiffTag::Equal => DiffOp::Equal {
                    old_index,
                    new_index,
                    len: old_len,
                },
                DiffTag::Delete => DiffOp::Delete {
                    old_index,
                    old_len,
                    new_index,
                },
                DiffTag::Insert => DiffOp::Insert {
                    old_index,
                    new_index,
                    new_len,
                },
                DiffTag::Replace => DiffOp::Replace {
                    old_index,
                    old_len,
                    new_index,
                    new_len,
                },
            }
        })
        .collect()
}

/// The lines of TEXT, each with its line feed: what the places of [`line_ops`] count.
pub fn lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

/// The operations that turn the lines OLD into the lines NEW. After LIMIT the rest comes out coarser and is still right.
pub fn line_ops(old: &[&str], new: &[&str], limit: Option<Duration>) -> Vec<DiffOp> {
    let mut by = TextDiff::configure();
    by.algorithm(Algorithm::Myers);
    if let Some(limit) = limit {
        by.timeout(limit);
    }
    placed(by.diff_slices(old, new).ops())
}

/// The hunks of DIFF with RADIUS lines around each change, as a unified diff has them.
pub fn hunks<'d>(
    diff: &'d TextDiff<'d, 'd, 'd, str>,
    radius: usize,
) -> Vec<UnifiedDiffHunk<'d, 'd, 'd, 'd, str>> {
    group_diff_ops(placed(diff.ops()), radius)
        .into_iter()
        .filter(|ops| !ops.is_empty())
        .map(|ops| UnifiedDiffHunk::new(ops, diff, true))
        .collect()
}

/// The unified diff of OLD to NEW with RADIUS lines around each change, under the two file names of HEADER. Empty when the
/// texts are the same.
pub fn unified(old: &str, new: &str, radius: usize, header: Option<(&str, &str)>) -> String {
    let diff = TextDiff::from_lines(old, new);
    let body: String = hunks(&diff, radius).iter().map(|h| h.to_string()).collect();
    match header {
        Some((from, to)) if !body.is_empty() => format!("--- {from}\n+++ {to}\n{body}"),
        _ => body,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// OLD with the operations applied at their places, the last one first, as an edit of a stream applies them.
    fn applied(old: &[&str], new: &[&str], ops: &[DiffOp]) -> String {
        let mut text = old.to_vec();
        for op in ops.iter().rev().filter(|op| op.tag() != DiffTag::Equal) {
            text.splice(op.old_range(), new[op.new_range()].iter().copied());
        }
        text.concat()
    }

    /// Texts of few different lines: a diff of them has many ways to tidy.
    fn text() -> impl Strategy<Value = String> {
        prop::collection::vec(prop::sample::select(vec!["}\n", "\n", "a\n", "b\n"]), 0..14)
            .prop_map(|l| l.concat())
    }

    #[test]
    fn an_insertion_that_moved_over_a_deletion_has_its_place() {
        let (old, new) = (["a\n", "b\n"], ["b\n", "b\n", "a\n"]);
        let ops = line_ops(&old, &new, None);
        assert_eq!(applied(&old, &new, &ops), "b\nb\na\n", "{ops:?}");
    }

    proptest! {
        #[test]
        fn the_operations_turn_the_old_text_into_the_new_one(a in text(), b in text()) {
            let (old, new) = (lines(&a), lines(&b));
            let ops = line_ops(&old, &new, None);
            prop_assert_eq!(applied(&old, &new, &ops), b.clone(), "{:?}", ops);
            for op in ops.iter().filter(|op| op.tag() == DiffTag::Equal) {
                prop_assert_eq!(&old[op.old_range()], &new[op.new_range()]);
            }
        }

        /// The numbers of each `@@` line name the lines that stand below it.
        #[test]
        fn a_hunk_says_where_its_lines_are(a in text(), b in text(), radius in 0usize..4) {
            let diff = TextDiff::from_lines(a.as_str(), b.as_str());
            let (old, new) = (lines(&a), lines(&b));
            for hunk in hunks(&diff, radius) {
                let ops = hunk.ops();
                let (first, last) = (ops[0], ops[ops.len() - 1]);
                let side = |without: similar::ChangeTag| -> Vec<&str> {
                    hunk.iter_changes()
                        .filter(|c| c.tag() != without)
                        .map(|c| c.value())
                        .collect()
                };
                prop_assert_eq!(
                    side(similar::ChangeTag::Insert),
                    &old[first.old_range().start..last.old_range().end]
                );
                prop_assert_eq!(
                    side(similar::ChangeTag::Delete),
                    &new[first.new_range().start..last.new_range().end]
                );
            }
        }
    }
}
