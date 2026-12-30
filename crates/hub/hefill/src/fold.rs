//! What a large read answers instead of every line (`code op=read`). Pure: the file's text, the wanted range and the
//! definitions of the file in, the lines to send out. Signatures, the first doc line and the small items stay; each long
//! body is one line with its range and size. A range that lies inside one definition is never folded: the agent asked
//! for that definition, so it is sent, cut at [`CUT_BYTES`] with `more: lines A-B`.

/// A range of more bytes than this is folded.
pub const FOLD_BYTES: usize = 12_000;
/// The most bytes of lines that one answer holds; the rest is named (`more: lines A-B`).
pub const CUT_BYTES: usize = 24_000;
/// A function of at most this many lines stays in full.
const SMALL_FN: u32 = 8;
/// A definition that is no function (a table, a long constant) of more lines than this is folded too.
const SMALL_OTHER: u32 = 60;
/// The fewest lines that are worth one line in their place.
const WORTH: u32 = 6;
/// How far below its first line a signature's end is looked for.
const SIG_LINES: u32 = 8;

/// One definition of the file, as an outline names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Def {
    pub kind: String,
    /// The first and the last line (1-based, both in).
    pub start: u32,
    pub end: u32,
}

impl Def {
    fn function(&self) -> bool {
        matches!(
            self.kind.as_str(),
            "function" | "method" | "constructor" | "macro" | "test"
        )
    }
}

/// A part of a folded answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Piece {
    /// Lines that are sent.
    Lines(u32, u32),
    /// Lines that are not sent: their range and size.
    Body { from: u32, to: u32, bytes: usize },
}

/// How a read of a range is answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shape {
    /// Every line.
    Full,
    /// The lines up to this one, and the rest is named.
    Cut(u32),
    /// The pieces in line order; `more` is the first line past the answer's bound.
    Folded {
        pieces: Vec<Piece>,
        more: Option<u32>,
    },
}

/// The shape of the answer to a read of the lines START to END of the file of PATH with the text FILE, whose definitions
/// are DEFS (none for a language with no grammar).
pub fn shape(path: &str, file: &str, start: u32, end: u32, defs: &[Def]) -> Shape {
    let lines: Vec<&str> = file.split_inclusive('\n').collect();
    let start = start.max(1);
    let end = end.min(lines.len() as u32);
    if end < start || size(&lines, start, end) <= FOLD_BYTES {
        return Shape::Full;
    }
    let document = [".md", ".markdown", ".org"]
        .iter()
        .any(|x| path.ends_with(x));
    let marked = if document {
        headings(path, &lines)
    } else {
        Vec::new()
    };
    // what the agent asked for is one thing: a section of a document, or one definition with what stands above it. It
    // is sent, never folded, so that the range that a fold names leads to its text.
    let within_one = if document {
        !(start + 1..=end).any(|n| marked.get(n as usize - 1) == Some(&true))
    } else {
        defs.iter().any(|d| {
            d.end >= end
                && (d.start <= start || lead(&lines, start, d.start))
                // a definition with functions in it is a container, unless it is a function itself
                && (d.function()
                    || !defs
                        .iter()
                        .any(|f| f.function() && f != d && f.start >= d.start && f.end <= d.end))
        })
    };
    if within_one {
        return cut(&lines, start, end);
    }
    let mut hidden = if document {
        sections(&marked, &lines, start, end)
    } else {
        bodies(&lines, start, end, defs)
    };
    if hidden.is_empty() {
        return cut(&lines, start, end);
    }
    if !document {
        extra_doc_lines(&lines, start, end, &mut hidden);
    }
    hidden.sort_by_key(|h| h.from);
    let mut pieces = Vec::new();
    let (mut at, mut sent) = (start, 0usize);
    let mut more = None;
    for h in hidden
        .iter()
        .chain(std::iter::once(&Hidden::end_of(end + 1)))
    {
        if h.from < at {
            continue;
        }
        if h.from > at {
            let last = h.from - 1;
            let bytes = size(&lines, at, last);
            if sent + bytes > CUT_BYTES {
                // an answer sends a line at least
                let least = if pieces.is_empty() { at } else { at - 1 };
                let fit = fitting(&lines, at, last, CUT_BYTES.saturating_sub(sent)).max(least);
                if fit >= at {
                    pieces.push(Piece::Lines(at, fit));
                }
                more = Some(fit + 1);
                break;
            }
            sent += bytes;
            pieces.push(Piece::Lines(at, last));
        }
        if h.from > end {
            break;
        }
        if h.named {
            pieces.push(Piece::Body {
                from: h.from,
                to: h.to,
                bytes: size(&lines, h.from, h.to),
            });
        }
        at = h.to + 1;
    }
    Shape::Folded { pieces, more }
}

/// Lines that are left out; `named`: one line stands in their place (else it is the answer's end).
struct Hidden {
    from: u32,
    to: u32,
    named: bool,
}

impl Hidden {
    fn end_of(from: u32) -> Hidden {
        Hidden {
            from,
            to: from,
            named: false,
        }
    }
}

fn size(lines: &[&str], from: u32, to: u32) -> usize {
    (from..=to)
        .filter_map(|n| lines.get(n as usize - 1))
        .map(|l| l.len())
        .sum()
}

/// The last line from FROM on so that the lines up to it have at most BYTES (FROM - 1 when not even one has).
fn fitting(lines: &[&str], from: u32, to: u32, bytes: usize) -> u32 {
    let mut total = 0;
    for n in from..=to {
        total += lines.get(n as usize - 1).map_or(0, |l| l.len());
        if total > bytes {
            return n - 1;
        }
    }
    to
}

/// Every line when it fits in [`CUT_BYTES`], else the first ones (one at least).
fn cut(lines: &[&str], start: u32, end: u32) -> Shape {
    let last = fitting(lines, start, end, CUT_BYTES).max(start);
    if last >= end {
        Shape::Full
    } else {
        Shape::Cut(last)
    }
}

/// The bodies of the long definitions that the range touches, the outermost of nested ones.
fn bodies(lines: &[&str], start: u32, end: u32, defs: &[Def]) -> Vec<Hidden> {
    let mut long: Vec<&Def> = defs
        .iter()
        .filter(|d| {
            let n = d.end.saturating_sub(d.start) + 1;
            let holds_fn = defs
                .iter()
                .any(|f| f.function() && f != *d && f.start >= d.start && f.end <= d.end);
            if d.function() {
                n > SMALL_FN
            } else {
                n > SMALL_OTHER && !holds_fn
            }
        })
        .filter(|d| d.start <= end && d.end >= start)
        .collect();
    long.sort_by_key(|d| (d.start, std::cmp::Reverse(d.end)));
    let mut out: Vec<Hidden> = Vec::new();
    let mut done = 0;
    for d in long {
        if d.start <= done {
            continue;
        }
        let from = (signature_end(lines, d) + 1).max(start);
        let to = d.end.min(end);
        if to >= from && to - from + 1 >= WORTH {
            out.push(Hidden {
                from,
                to,
                named: true,
            });
            done = d.end;
        }
    }
    out
}

/// The last line of D's signature: the first that opens its body, else its first line.
fn signature_end(lines: &[&str], d: &Def) -> u32 {
    (d.start..=d.end.min(d.start + SIG_LINES))
        .find(|n| {
            lines.get(*n as usize - 1).is_some_and(|l| {
                let l = l.trim_end();
                l.ends_with('{') || l.ends_with(':') || l.ends_with(" do") || l.ends_with(" =")
            })
        })
        .unwrap_or(d.start)
}

/// The doc comment lines after the first of each long run of them.
fn extra_doc_lines(lines: &[&str], start: u32, end: u32, hidden: &mut Vec<Hidden>) {
    let doc = |n: u32| {
        lines.get(n as usize - 1).is_some_and(|l| {
            let l = l.trim_start();
            l.starts_with("///") || l.starts_with("//!")
        })
    };
    let covered = |n: u32, hidden: &[Hidden]| hidden.iter().any(|h| h.from <= n && n <= h.to);
    let mut extra = Vec::new();
    let mut n = start + 1;
    while n <= end {
        if doc(n) && doc(n - 1) && !covered(n, hidden) {
            let from = n;
            while n < end && doc(n + 1) && !covered(n + 1, hidden) {
                n += 1;
            }
            // a short run costs less than the line that would name it
            if n + 1 - from >= WORTH {
                extra.push(Hidden {
                    from,
                    to: n,
                    named: true,
                });
            }
        }
        n += 1;
    }
    hidden.extend(extra);
}

/// Whether the lines FROM to the one before TO are only what stands above a definition: its doc comment, its attributes.
fn lead(lines: &[&str], from: u32, to: u32) -> bool {
    (from..to).all(|n| {
        lines.get(n as usize - 1).is_some_and(|l| {
            let l = l.trim_start();
            l.trim_end().is_empty()
                || ["//", "#[", "#![", "/*", "*", "@"]
                    .iter()
                    .any(|m| l.starts_with(m))
        })
    })
}

/// Which lines of a document are headings; a `#` in a fenced block is none.
fn headings(path: &str, lines: &[&str]) -> Vec<bool> {
    let mark = if path.ends_with(".org") { '*' } else { '#' };
    let mut fence = false;
    lines
        .iter()
        .map(|l| {
            if l.trim_start().starts_with("```") {
                fence = !fence;
            }
            let rest = l.trim_start_matches(mark);
            !fence && rest.len() < l.len() && rest.starts_with(' ')
        })
        .collect()
}

/// A document folded: each heading and the first line of text under it; the rest of the section is one line.
fn sections(headings: &[bool], lines: &[&str], start: u32, end: u32) -> Vec<Hidden> {
    let heading = |n: u32| headings.get(n as usize - 1) == Some(&true);
    let mut out = Vec::new();
    let mut n = start;
    while n <= end {
        // the lines kept of a section: its heading, the blank lines after it and its first line of text
        let mut at = n;
        if heading(at) {
            at += 1;
        }
        while at <= end
            && !heading(at)
            && lines
                .get(at as usize - 1)
                .is_some_and(|l| l.trim().is_empty())
        {
            at += 1;
        }
        if at <= end && !heading(at) {
            at += 1;
        }
        let mut to = at;
        while to <= end && !heading(to) {
            to += 1;
        }
        if to > at && to - at >= WORTH {
            out.push(Hidden {
                from: at,
                to: to - 1,
                named: true,
            });
        }
        n = to.max(n + 1);
    }
    out
}

#[cfg(test)]
mod tests;
