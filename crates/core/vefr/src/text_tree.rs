//! The text tree: a B+ tree whose nodes are shared between copies, so a copy of the text costs one counter. A leaf holds
//! entries: a page of typed text with a fixed size, or a range of the mapped file. Each node holds the bytes, chars and
//! lines of its children in three flat arrays.
//!
//! test-pattern: property (P). The model is a plain list of bytes. Files are written in the sandbox's temp HOME.

use std::ops::Range;
use std::sync::Arc;

use crate::original::Original;

/// The most children of a node.
pub(crate) const FAN: usize = 16;
/// The largest page.
pub(crate) const PAGE: usize = 2048;

/// The bytes, chars and lines of a part of the text. A char is a lead byte; a line is a newline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Sum {
    pub bytes: usize,
    pub chars: usize,
    pub lines: usize,
}

/// One entry of a leaf. Its length is in the leaf's array of bytes.
#[derive(Clone, Debug)]
pub(crate) enum Entry {
    /// A range of the mapped original, from this offset.
    Mapped(u64),
    /// Typed text. The allocation has a fixed size; the used part is the entry's length.
    Page(Arc<[u8]>),
}

impl Entry {
    pub(crate) fn bytes<'a>(&'a self, _len: usize, _orig: Option<&'a Original>) -> &'a [u8] {
        &[]
    }
}

/// An entry with its sums, for the bulk build.
#[derive(Clone, Debug)]
pub(crate) struct Item {
    pub sum: Sum,
    pub entry: Entry,
}

/// An entry that a search found, with the sums of all text before it.
#[derive(Clone, Copy)]
pub(crate) struct Found<'a> {
    pub before: Sum,
    pub sum: Sum,
    pub entry: &'a Entry,
}

impl<'a> Found<'a> {
    pub(crate) fn bytes(&self, orig: Option<&'a Original>) -> &'a [u8] {
        self.entry.bytes(self.sum.bytes, orig)
    }
}

/// What a search counts.
#[derive(Clone, Copy, Debug)]
pub(crate) enum By {
    Bytes,
    Chars,
    /// The entry that holds the newline with this number (from 1).
    Lines,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Tree;

impl Tree {
    pub(crate) fn from_items(_items: Vec<Item>) -> Tree {
        Tree
    }

    pub(crate) fn total(&self) -> Sum {
        Sum::default()
    }

    /// Replaces the bytes of `range` with `text`.
    pub(crate) fn replace(&mut self, _range: Range<usize>, _text: &[u8], _orig: Option<&Original>) {
    }

    pub(crate) fn find(&self, _by: By, _target: usize) -> Option<Found<'_>> {
        None
    }

    /// The entries in order, from the one that holds byte `off`.
    pub(crate) fn iter_from(&self, _off: usize) -> impl Iterator<Item = Found<'_>> {
        std::iter::empty()
    }

    /// The broken rule of the tree, if one: the sums of each node, one depth, the sizes of nodes and pages.
    #[cfg(test)]
    pub(crate) fn audit(&self, _orig: Option<&Original>) -> Result<(), String> {
        Ok(())
    }
}

/// Typed text as pages.
pub(crate) fn pages(_bytes: &[u8]) -> Vec<Item> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use proptest::prelude::*;

    use super::*;

    fn count(b: &[u8]) -> Sum {
        Sum {
            bytes: b.len(),
            chars: b.iter().filter(|&&c| (c as i8) >= -0x40).count(),
            lines: b.iter().filter(|&&c| c == b'\n').count(),
        }
    }

    fn text(t: &Tree, orig: Option<&Original>) -> Vec<u8> {
        t.iter_from(0)
            .flat_map(|f| f.bytes(orig).to_vec())
            .collect()
    }

    /// The char boundary at or before `i`.
    fn floor(m: &[u8], mut i: usize) -> usize {
        while i > 0 && i < m.len() && (m[i] as i8) < -0x40 {
            i -= 1;
        }
        i
    }

    /// One edit: where (a share of the text), how much it deletes, and what it types.
    #[derive(Clone, Debug)]
    struct Op {
        at: f64,
        del: usize,
        ins: String,
        hold: bool,
        drop: bool,
    }

    fn op() -> impl Strategy<Value = Op> {
        let ins = prop_oneof![
            5 => "[a-z é中😀\n]{0,12}",
            2 => "[a-z\n]{200,900}",
            1 => "[a-z\n]{2000,9000}",
        ];
        let del = prop_oneof![6 => 0usize..20, 2 => 0usize..3000, 1 => 0usize..40_000];
        (
            0.0f64..=1.0,
            del,
            ins,
            proptest::bool::weighted(0.1),
            proptest::bool::weighted(0.1),
        )
            .prop_map(|(at, del, ins, hold, drop)| Op {
                at,
                del,
                ins,
                hold,
                drop,
            })
    }

    /// Makes the edits on the tree and on the list of bytes, and compares all sums after each.
    fn run(
        mut tree: Tree,
        mut model: Vec<u8>,
        orig: Option<&Original>,
        ops: &[Op],
    ) -> Result<(), TestCaseError> {
        prop_assert_eq!(text(&tree, orig), model.clone());
        let mut held: Vec<(Tree, Vec<u8>)> = Vec::new();
        for o in ops {
            let at = floor(&model, (o.at * model.len() as f64) as usize);
            let end = floor(&model, (at + o.del).min(model.len())).max(at);
            if o.hold {
                held.push((tree.clone(), model.clone()));
            }
            if o.drop && !held.is_empty() {
                held.remove(0);
            }
            tree.replace(at..end, o.ins.as_bytes(), orig);
            model.splice(at..end, o.ins.bytes());
            prop_assert_eq!(tree.audit(orig), Ok(()));
            prop_assert_eq!(tree.total(), count(&model));
            prop_assert!(
                text(&tree, orig) == model,
                "the text differs after the edit at {}..{}",
                at,
                end
            );
        }
        for (copy, then) in &held {
            prop_assert_eq!(copy.audit(orig), Ok(()));
            prop_assert!(text(copy, orig) == *then, "an edit changed a copy");
        }
        searches(&tree, &model, orig)
    }

    /// Each search finds the entry that holds the place, with the sums before it.
    fn searches(tree: &Tree, model: &[u8], orig: Option<&Original>) -> Result<(), TestCaseError> {
        let total = count(model);
        for off in (0..total.bytes).step_by(total.bytes / 97 + 1) {
            let f = tree.find(By::Bytes, off).expect("a byte of the text");
            prop_assert!(f.before.bytes <= off && off < f.before.bytes + f.sum.bytes);
            prop_assert_eq!(f.before, count(&model[..f.before.bytes]));
            prop_assert_eq!(
                f.bytes(orig),
                &model[f.before.bytes..f.before.bytes + f.sum.bytes]
            );
        }
        for c in (0..total.chars).step_by(total.chars / 97 + 1) {
            let f = tree.find(By::Chars, c).expect("a char of the text");
            prop_assert!(f.before.chars <= c && c < f.before.chars + f.sum.chars);
        }
        for n in (1..=total.lines).step_by(total.lines / 97 + 1) {
            let f = tree.find(By::Lines, n).expect("a newline of the text");
            prop_assert!(f.before.lines < n && n <= f.before.lines + f.sum.lines);
        }
        prop_assert!(tree.find(By::Bytes, total.bytes).is_none());
        Ok(())
    }

    fn lines(n: usize) -> Vec<u8> {
        (0..n)
            .flat_map(|i| format!("row {i} é中\n").into_bytes())
            .collect()
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 24, failure_persistence: None, ..ProptestConfig::default() })]

        #[test]
        fn random_edits_of_typed_text_match_the_bytes(
            rows in 0usize..6000,
            ops in proptest::collection::vec(op(), 1..120),
        ) {
            let model = lines(rows);
            run(Tree::from_items(pages(&model)), model, None, &ops)?;
        }
    }

    #[test]
    fn random_edits_of_a_mapped_file_match_the_bytes() {
        saman::entry(|b| {
            let sb = raun::Sandbox::new();
            let path = sb.home().join("mapped.txt");
            let model = lines(20_000);
            let mut f = eitri::create_exclusive(b, &path, 0o600).expect("the file is made");
            f.write_all(&model).expect("written");
            drop(f);
            let orig = Original::open(b, &path).expect("mapped");
            let items: Vec<Item> = (0..model.len())
                .step_by(4096)
                .map(|at| {
                    let part = &model[at..model.len().min(at + 4096)];
                    Item {
                        sum: count(part),
                        entry: Entry::Mapped(at as u64),
                    }
                })
                .collect();
            let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig {
                cases: 12,
                failure_persistence: None,
                ..ProptestConfig::default()
            });
            let r = runner.run(&proptest::collection::vec(op(), 1..80), |ops| {
                run(
                    Tree::from_items(items.clone()),
                    model.clone(),
                    Some(&orig),
                    &ops,
                )
            });
            assert!(r.is_ok(), "{r:?}");
        })
        .unwrap();
    }

    #[test]
    fn pages_stay_full_under_random_typing() {
        let mut model = lines(20_000);
        let mut tree = Tree::from_items(pages(&model));
        let mut at = 0usize;
        for i in 0..20_000usize {
            at = floor(&model, (at + 7919 * 131 + i) % model.len());
            tree.replace(at..at, b"typed ", None);
            model.splice(at..at, *b"typed ");
        }
        let entries = tree.iter_from(0).count();
        assert!(entries > 0, "the tree holds the text");
        let fill = model.len() as f64 / (entries * PAGE) as f64;
        assert!(fill >= 0.7, "the pages are {:.0} % full", fill * 100.0);
    }
}
