//! The edits that turn one text into another: a line diff, then the differing chars of each changed block.

use similar::{Algorithm, DiffTag, TextDiff};
use std::time::Duration;

/// The most that one text's differences take. When it ends, the rest comes out coarser (a whole stretch goes and another
/// comes) and still turns the old text into the new one. The thread of the store waits for it.
const DIFF_LIMIT: Duration = Duration::from_millis(100);

/// One edit: at char `pos`, `del` goes and `ins` comes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Edit {
    pub pos: usize,
    pub del: Vec<char>,
    pub ins: Vec<char>,
}

/// The lines of `t` (each with its newline), and the char offset of each line's start (one more: the end of the text).
fn lines(t: &[char]) -> (Vec<&[char]>, Vec<usize>) {
    let mut out = Vec::new();
    let mut starts = Vec::new();
    let mut from = 0;
    for (i, c) in t.iter().enumerate() {
        if *c == '\n' {
            starts.push(from);
            out.push(&t[from..=i]);
            from = i + 1;
        }
    }
    if from < t.len() {
        starts.push(from);
        out.push(&t[from..]);
    }
    starts.push(t.len());
    (out, starts)
}

/// The edits that turn `old` into `new`, last first (each position is valid when the edits apply in this order).
pub(crate) fn char_edits(old: &[char], new: &[char]) -> Vec<Edit> {
    let (ol, os) = lines(old);
    let (nl, ns) = lines(new);
    let mut out = Vec::new();
    let started = stund::Instant::now();
    let left = || DIFF_LIMIT.saturating_sub(started.elapsed());
    let owned = |l: &[&[char]]| {
        l.iter()
            .map(|l| l.iter().collect())
            .collect::<Vec<String>>()
    };
    let (os_text, ns_text) = (owned(&ol), owned(&nl));
    let os_lines: Vec<&str> = os_text.iter().map(String::as_str).collect();
    let ns_lines: Vec<&str> = ns_text.iter().map(String::as_str).collect();
    let mut by = TextDiff::configure();
    by.algorithm(Algorithm::Myers).timeout(left());
    for op in spor::diff::placed(by.diff_slices(&os_lines, &ns_lines).ops()) {
        let (tag, o, n) = op.as_tag_tuple();
        if tag == DiffTag::Equal {
            continue;
        }
        let (a, b) = (&old[os[o.start]..os[o.end]], &new[ns[n.start]..ns[n.end]]);
        refine(os[o.start], a, b, left(), &mut out);
    }
    out.reverse();
    out
}

/// The most chars (both sides) of a changed block that get a char diff; a larger block is cut to its differing middle.
const REFINE_MAX: usize = 10_000;

/// The char edits inside one changed block `a` to `b` (which starts at char `at` of the old text), first first.
///
/// A char diff, not only the block's common start and end: when every line of a stretch changes (a formatter's
/// semicolons), the block is the whole stretch, and an edit that spans it would also remove what another writer typed
/// in the middle.
fn refine(at: usize, a: &[char], b: &[char], left: Duration, out: &mut Vec<Edit>) {
    if a.len() + b.len() > REFINE_MAX {
        let pre = a.iter().zip(b).take_while(|(x, y)| x == y).count();
        let suf = a[pre..]
            .iter()
            .rev()
            .zip(b[pre..].iter().rev())
            .take_while(|(x, y)| x == y)
            .count();
        let (del, ins) = (&a[pre..a.len() - suf], &b[pre..b.len() - suf]);
        if !del.is_empty() || !ins.is_empty() {
            out.push(Edit {
                pos: at + pre,
                del: del.to_vec(),
                ins: ins.to_vec(),
            });
        }
        return;
    }
    let (old, new): (String, String) = (a.iter().collect(), b.iter().collect());
    let mut by = TextDiff::configure();
    by.algorithm(Algorithm::Myers).timeout(left);
    for op in spor::diff::placed(by.diff_chars(&old, &new).ops()) {
        let (tag, o, n) = op.as_tag_tuple();
        if tag != DiffTag::Equal {
            out.push(Edit {
                pos: at + o.start,
                del: a[o].to_vec(),
                ins: b[n].to_vec(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(old: &str, edits: &[Edit]) -> String {
        let mut t: Vec<char> = old.chars().collect();
        for e in edits {
            t.splice(e.pos..e.pos + e.del.len(), e.ins.iter().copied());
        }
        t.into_iter().collect()
    }

    #[test]
    fn the_edits_turn_old_into_new() {
        let cases = [
            ("", ""),
            ("", "a\nb"),
            ("a\nb\n", ""),
            ("one\ntwo\nthree\n", "one\n2\nthree\nfour"),
            ("x\r\ny\r\n", "x\r\nz\r\ny\r\n"),
            ("abc", "abXc"),
            ("a\nb\nc\nd\n", "d\nc\nb\na\n"),
        ];
        for (old, new) in cases {
            let (o, n): (Vec<char>, Vec<char>) = (old.chars().collect(), new.chars().collect());
            assert_eq!(apply(old, &char_edits(&o, &n)), new, "{old:?} to {new:?}");
        }
    }

    #[test]
    fn a_change_in_every_line_is_one_small_edit_for_each_line() {
        let old: Vec<char> = (0..60)
            .flat_map(|k| format!("line {k:02}\n").chars().collect::<Vec<_>>())
            .collect();
        let new: Vec<char> = (0..60)
            .flat_map(|k| format!("line {k:02};\n").chars().collect::<Vec<_>>())
            .collect();
        let e = char_edits(&old, &new);
        assert_eq!(e.len(), 60);
        assert!(e.iter().all(|x| x.del.is_empty() && x.ins == [';']));
        assert!(e.windows(2).all(|w| w[0].pos > w[1].pos), "last first");
    }

    #[test]
    fn an_edit_is_trimmed_to_the_differing_chars() {
        let (o, n): (Vec<char>, Vec<char>) = (
            "line 03\n".chars().collect(),
            "line 03;\n".chars().collect(),
        );
        let e = char_edits(&o, &n);
        assert_eq!(
            e,
            vec![Edit {
                pos: 7,
                del: vec![],
                ins: vec![';']
            }]
        );
    }
}
