//! An edit is at the lines that it names: the overlay's text is the old text with the named lines replaced, also when the old
//! and the new text share many lines, and a merge puts each side's lines at their place.
//!
//! test-pattern: real store (D), and texts that share most of their lines (P). One service for each test; nothing sleeps.

use super::*;
use proptest::prelude::*;
use proptest::strategy::ValueTree;
use proptest::test_runner::TestRunner;

/// The lines FIRST to LAST (from 1, both in) are replaced by a text.
type Edit = (u32, u32, String);

/// TEXT with the lines of EDITS, in order, replaced.
fn replaced(text: &str, edits: &[Edit]) -> String {
    let mut lines: Vec<&str> = text.split_inclusive('\n').collect();
    for (first, last, new) in edits.iter().rev() {
        lines.splice(*first as usize - 1..*last as usize, [new.as_str()]);
    }
    lines.concat()
}

/// Each of CASES is a file of its own, and its edits are parts of one handle in one call: the overlay has each text as
/// [`replaced`] gives it.
async fn edits_are_at_their_lines(dir: &Path, cases: Vec<(String, Vec<Edit>)>) {
    let svc = service(dir).await;
    let root = dir.join("w");
    let s = seat(&svc, &root, "ext:claude:1-ab").await;
    for (i, (text, edits)) in cases.iter().enumerate() {
        let path = format!("f{i}.rs");
        disk(&root, &path, text).await;
        let held = Handle::in_file(&path, None, text, 1, text.lines().count() as u32);
        let changes = edits
            .iter()
            .map(|(start, end, new)| Change {
                at: Target::Within {
                    held: held.clone(),
                    start: *start,
                    end: *end,
                },
                new: new.clone(),
            })
            .collect();
        let out = svc.overlay_edit(&s, changes).await.unwrap();
        let all_in = out.iter().all(|o| matches!(o, Outcome::In { .. }));
        assert!(all_in, "{text:?} {edits:?}: {out:?}");
    }
    let files = svc.overlay_files(&s).await.unwrap();
    for (i, (text, edits)) in cases.iter().enumerate() {
        let path = format!("f{i}.rs");
        let after = files
            .iter()
            .find(|c| c.path == path)
            .map_or(Some(text.as_str()), |c| c.after.as_deref());
        let want = replaced(text, edits);
        assert_eq!(after, Some(want.as_str()), "{text:?} {edits:?}");
    }
}

const JOIN: &str = "    fn synced(&self) {
        while sync(self.b, self.root.path()).unwrap().is_some() {}
    }

    fn join(&self, most: usize, skip: &BTreeSet<Name>) -> Option<Tried> {
        flatten(self.b, self.root.path(), most, skip).unwrap()
    }
";

/// [D] The two calls of 2026-12-28 that put `fn join` inside `fn synced`, and cut it in its middle, on the lines around them.
#[test]
fn a_new_text_that_shares_lines_with_the_old_one_goes_to_its_lines() {
    let first = "    }

    pub fn housekeeping(&self, stack_max: usize) {
        while sync(self.b, self.root.path()).unwrap().is_some() {}
        flatten(self.b, self.root.path(), stack_max).unwrap();
        self.sweep();
    }

    fn sweep(&self) -> Swept {
        sweep(self.b, &mut self.reg())
    }

    fn reg(&self) -> Register {
        Register::open(self.b, self.root.path()).unwrap()
";
    let housekeeping = "    /// The syncs, then each flat folder that is owed at MOST parts, and what nothing needs goes.
    pub fn housekeeping(&self, most: usize) {
        self.synced();
        let mut tried = BTreeSet::new();
        while let Some(t) = self.join(most, &tried) {
            tried.insert(t.name);
        }
        self.sweep();
    }

";
    let second = "impl Case {
    fn synced(&self) {
        while sync(self.b, self.root.path()).unwrap().is_some() {}
        fn join(&self, most: usize, skip: &BTreeSet<Name>) -> Option<Tried> {
            flatten(self.b, self.root.path(), most, skip).unwrap()
        }
    }

    fn sweep(&self) -> Swept {
        sweep(self.b, &mut self.reg())
    }
}
";
    let one = vec![
        (3, 7, format!("{housekeeping}{JOIN}")),
        (13, 14, String::new()),
    ];
    let two = vec![(2, 7, JOIN.to_owned())];
    let d = tempfile::tempdir().unwrap();
    run(edits_are_at_their_lines(
        d.path(),
        vec![(first.to_owned(), one), (second.to_owned(), two)],
    ));
}

/// Lines of few kinds, so that texts of them share most of their lines.
fn lines(most: usize) -> impl Strategy<Value = Vec<&'static str>> {
    prop::collection::vec(
        prop::sample::select(vec!["}\n", "\n", "a();\n", "b();\n"]),
        0..most,
    )
}

/// A text and edits of it that do not overlap: each has the lines before it that stay, the lines that go, and the new ones.
fn case() -> impl Strategy<Value = (String, Vec<Edit>)> {
    let edit = (0u32..3, 1u32..5, lines(6));
    (lines(16), prop::collection::vec(edit, 1..4)).prop_map(|(old, edits)| {
        let old = [vec!["fn f() {\n"], old].concat();
        let (mut at, mut out) = (1, Vec::new());
        for (stay, go, new) in edits {
            let (first, last) = (at + stay, at + stay + go - 1);
            if last as usize > old.len() {
                break;
            }
            out.push((first, last, new.concat()));
            at = last + 1;
        }
        if out.is_empty() {
            out.push((1, 1, "fn g() {\n".to_owned()));
        }
        (old.concat(), out)
    })
}

/// [P] Several edits of one handle in one call give the old text with the named lines replaced.
#[test]
fn the_text_after_a_call_is_the_old_text_with_the_named_lines_replaced() {
    let mut runner = TestRunner::deterministic();
    let cases = (0..200)
        .map(|_| case().new_tree(&mut runner).unwrap().current())
        .collect();
    let d = tempfile::tempdir().unwrap();
    run(edits_are_at_their_lines(d.path(), cases));
}

/// [D] The disk changed a line below the overlay's change: the merged text has both, each at its place.
#[test]
fn a_merge_puts_the_lines_of_each_side_at_their_place() {
    let base = "a\nb\nx\ny\nz\n";
    assert_eq!(
        merge3(base, "b\nb\na\nx\ny\nz\n", "a\nb\nx\ny\nZ\n").as_deref(),
        Some("b\nb\na\nx\ny\nZ\n")
    );
}
