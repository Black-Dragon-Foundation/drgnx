//! The one painter of the colours: the editor's, for our own languages, and the closed parse worker's, for the others.
//! A highlight query over a tree, with its limits of work, the parts of a tree that it is not asked about, and the
//! parse that goes before it. The limits stand here and nowhere else.

use std::cell::Cell;
use std::ops::{ControlFlow, Range};
use std::time::Duration;
use tree_sitter::{
    InputEdit, Language, Node, ParseOptions, ParseState, Parser, Point, Query, QueryCursor,
    QueryCursorOptions, QueryCursorState, StreamingIterator, Tree,
};

/// The work one query may do before it is stopped, in the runtime's own count: one unit is 1000 steps of the query over
/// the tree. It bounds the colours of any tree, in any language, by work and not by a clock.
pub const QUERY_WORK_MOST: u64 = 1000;

/// The work one query of a short range may do: a query of CHARS chars may do this and a unit for each 100 of them, at
/// most [`QUERY_WORK_MOST`]. A row of a person's file takes under 10 units; a hostile row took 800 (0.3 s).
const QUERY_ROW_WORK: u64 = 100;

/// A node with a longer run of children that have no name is in a [`heavy`] part: each step of the query over such a
/// child looks at all the siblings after it up to one with a name, so the cost grows with the square of the run.
const RUN_MOST: usize = 1000;

/// The work that the query of a range of CHARS chars may do.
pub fn row_work(chars: usize) -> u64 {
    (QUERY_ROW_WORK + chars as u64 / 100).min(QUERY_WORK_MOST)
}

/// The time the parse of a text of BYTES may take: 5 s, and 4 s for each MiB. A file of a person's takes a tenth of it
/// on a free machine, and a busy one is several times slower.
pub fn parse_time(bytes: usize) -> Duration {
    Duration::from_secs(5) + Duration::from_micros(bytes as u64 * 4)
}

/// The colours that there are: the closed list. Its number is what goes over a pipe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Colour {
    Keyword,
    Function,
    String,
    Type,
    Constant,
    Comment,
    Punctuation,
}

impl Colour {
    const ALL: [Colour; 7] = [
        Colour::Keyword,
        Colour::Function,
        Colour::String,
        Colour::Type,
        Colour::Constant,
        Colour::Comment,
        Colour::Punctuation,
    ];

    /// The colour of NUMBER, when it is one of the list.
    pub fn of_number(number: u32) -> Option<Colour> {
        Colour::ALL.get(usize::try_from(number).ok()?).copied()
    }

    /// The colour of the capture NAME: the longest dot-prefix of NAME that is known (`keyword.control` is `keyword`).
    pub fn of_capture(name: &str) -> Option<Colour> {
        let mut prefix = name;
        loop {
            let known = match prefix {
                "keyword" => Some(Colour::Keyword),
                "function" => Some(Colour::Function),
                "string" => Some(Colour::String),
                "type" => Some(Colour::Type),
                "constant" | "number" | "boolean" => Some(Colour::Constant),
                "comment" => Some(Colour::Comment),
                "punctuation" | "operator" => Some(Colour::Punctuation),
                _ => None,
            };
            if known.is_some() {
                return known;
            }
            prefix = prefix.rsplit_once('.')?.0;
        }
    }
}

/// A language's highlight query, compiled, with the colour of each of its captures.
pub struct Layer {
    query: Query,
    colours: Vec<Option<Colour>>,
}

impl Layer {
    pub fn of(language: &Language, source: &str) -> villa::Result<Layer> {
        let query = Query::new(language, source).map_err(|e| {
            villa::Error::invalid(format!("The pack's highlights do not compile: {e}"))
        })?;
        let colours = query
            .capture_names()
            .iter()
            .map(|n| Colour::of_capture(n))
            .collect();
        Ok(Layer { query, colours })
    }

    /// Gives each span of NODE within BYTES to OUT, as bytes of the text, clipped to BYTES, in the order they paint.
    /// TEXT gives the bytes of a node. Adds the work of the query to WORK; false when the query was stopped at MOST,
    /// and then OUT got a part of the spans only.
    #[must_use]
    pub fn paint<T: AsRef<[u8]>>(
        &self,
        node: Node<'_>,
        bytes: &Range<usize>,
        text: impl Fn(Range<usize>) -> T,
        (work, most): (&Cell<u64>, u64),
        mut out: impl FnMut(Range<usize>, Colour),
    ) -> bool {
        let mut cursor = QueryCursor::new();
        cursor.set_byte_range(bytes.clone());
        let text = |node: Node<'_>| std::iter::once(text(node.byte_range()));
        let mut done = 0;
        let mut ask = |_: &QueryCursorState| {
            done += 1;
            work.set(work.get() + 1);
            if done < most {
                ControlFlow::Continue(())
            } else {
                ControlFlow::Break(())
            }
        };
        let mut caps = cursor.captures_with_options(
            &self.query,
            node,
            text,
            QueryCursorOptions::new().progress_callback(&mut ask),
        );
        while let Some((m, i)) = caps.next() {
            let c = m.captures()[*i];
            let Some(Some(colour)) = self.colours.get(c.index as usize) else {
                continue;
            };
            let r = c.node.byte_range();
            let (s, e) = (r.start.max(bytes.start), r.end.min(bytes.end));
            if s < e {
                out(s..e, *colour);
            }
        }
        drop(caps);
        done < most
    }
}

/// The byte ranges of the parts of TREE where a node has a run of more than [`RUN_MOST`] children with no name. Only an
/// error has such a run: a list of a grammar is a balanced tree, and its items have names. So the walk enters only what
/// has an error, and it calls itself nowhere.
pub fn heavy(tree: &Tree) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut left = vec![tree.root_node()];
    let mut cursor = tree.walk();
    while let Some(node) = left.pop() {
        if !node.has_error() {
            continue;
        }
        let (mut run, mut most, kept) = (0, 0, left.len());
        for child in node.children(&mut cursor) {
            run = if child.is_named() { 0 } else { run + 1 };
            most = run.max(most);
            left.push(child);
        }
        if most > RUN_MOST {
            left.truncate(kept);
            out.push(node.byte_range());
        }
    }
    out
}

/// The tree of BYTES, or none when STOP is cancelled: the parser asks between its steps.
pub fn parse_until(
    parser: &mut Parser,
    bytes: &[u8],
    old: Option<&Tree>,
    stop: &saman::Cancel,
) -> Option<Tree> {
    if stop.is_cancelled() {
        return None;
    }
    let mut ask = |_: &ParseState| {
        if stop.is_cancelled() {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    parser.parse_with_options(
        &mut |at, _| bytes.get(at..).unwrap_or_default(),
        old,
        Some(ParseOptions::new().progress_callback(&mut ask)),
    )
}

/// The one edit that turns BEFORE into AFTER: the bytes between their common start and their common end.
pub fn input_edit(before: &[u8], after: &[u8]) -> InputEdit {
    let most = before.len().min(after.len());
    let start = before.iter().zip(after).take_while(|(a, b)| a == b).count();
    let end = before[start..]
        .iter()
        .rev()
        .zip(after[start..].iter().rev())
        .take(most - start)
        .take_while(|(a, b)| a == b)
        .count();
    let (old_end, new_end) = (before.len() - end, after.len() - end);
    InputEdit {
        start_byte: start,
        old_end_byte: old_end,
        new_end_byte: new_end,
        start_position: point(before, start),
        old_end_position: point(before, old_end),
        new_end_position: point(after, new_end),
    }
}

/// The row and column (in bytes) of byte AT of BYTES.
fn point(bytes: &[u8], at: usize) -> Point {
    let head = &bytes[..at];
    let row = head.iter().filter(|&&b| b == b'\n').count();
    let column = head.iter().rev().take_while(|&&b| b != b'\n').count();
    Point { row, column }
}
