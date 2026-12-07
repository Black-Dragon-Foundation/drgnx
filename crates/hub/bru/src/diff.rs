//! The edits that turn one text into another: a line diff, then the differing chars of each changed block.

use similar::{Algorithm, DiffTag, capture_diff_slices};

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
    for op in capture_diff_slices(Algorithm::Myers, &ol, &nl) {
        let (tag, o, n) = op.as_tag_tuple();
        if tag == DiffTag::Equal {
            continue;
        }
        let (a, b) = (&old[os[o.start]..os[o.end]], &new[ns[n.start]..ns[n.end]]);
        let pre = a.iter().zip(b).take_while(|(x, y)| x == y).count();
        let suf = a[pre..]
            .iter()
            .rev()
            .zip(b[pre..].iter().rev())
            .take_while(|(x, y)| x == y)
            .count();
        let del = a[pre..a.len() - suf].to_vec();
        let ins = b[pre..b.len() - suf].to_vec();
        if !del.is_empty() || !ins.is_empty() {
            out.push(Edit {
                pos: os[o.start] + pre,
                del,
                ins,
            });
        }
    }
    out.reverse();
    out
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
