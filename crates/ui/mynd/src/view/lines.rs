//! The edits that know lines: Enter with the indent of its line, Tab and Shift+Tab, and the commands that delete, move,
//! copy, join and open lines. Each is one step at every one of the user's cursors. A line that two cursors are in is
//! changed once, and the cursors stay with the text that they were in.

use std::ops::Range;

use skjal::{Document, Grow, How, Sel};
use skra::Made;
use tafl::{Engine, Obj};
use vefr::{Buffer, Edit};

use super::ViewModel;
use super::by_text;
use super::edit::line_ending;
use super::motion::Body;
use crate::host::Documents;
use crate::line::Case;
use crate::store::Typed;

/// How many lines from the top are looked at to tell the indent.
pub(super) const LOOK: usize = 200;

/// How many chars of a line are read at once.
pub(super) const PIECE: usize = 64;

/// How the lines of a text are indented.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Indent {
    Tabs,
    Spaces(usize),
}

/// How a document is indented, with the width of its tab. A text that has no indent yet gets what its project declares
/// (`.editorconfig`), else spaces to that width.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Unit {
    pub indent: Indent,
    pub tab: usize,
}

impl Unit {
    pub fn of(d: &Document) -> Unit {
        let tab = d.tab() as usize;
        let declared = d.declared();
        let indent = indent_of(d.buffer()).unwrap_or(match (declared.tabs, declared.size) {
            (Some(true), _) => Indent::Tabs,
            (_, size) => Indent::Spaces(size.map_or(tab, |n| n as usize)),
        });
        Unit { indent, tab }
    }

    /// How many columns one level is.
    pub fn level(self) -> usize {
        match self.indent {
            Indent::Tabs => self.tab,
            Indent::Spaces(n) => n,
        }
    }

    /// What brings a text from column COL to the next level.
    fn fill(self, col: usize) -> String {
        match self.indent {
            Indent::Tabs => "\t".to_owned(),
            Indent::Spaces(n) => " ".repeat(n - col % n),
        }
    }

    /// The column after the blanks TEXT from column COL.
    pub fn cols(self, text: &str, col: usize) -> usize {
        text.chars().fold(col, |c, ch| {
            if ch == '\t' {
                c + self.tab - c % self.tab
            } else {
                c + 1
            }
        })
    }
}

/// The indent that Tab puts in D and the width of its tab: what its lines use, else what its project declares, else
/// spaces to the tab width.
pub fn tab_unit(d: &Document) -> (Indent, usize) {
    let unit = Unit::of(d);
    (unit.indent, unit.tab)
}

/// How the lines of BUF are indented: with tabs when more lines start with one than with spaces, else with the step that
/// most lines are in or out from the line before (2 to 8 spaces), so that a few aligned lines do not count. A text whose
/// lines are all as deep has the smallest depth. None when no line of the first [`LOOK`] is indented.
pub fn indent_of(buf: &Buffer) -> Option<Indent> {
    const MOST: usize = 8;
    let (mut tabs, mut spaces, mut least) = (0, 0, usize::MAX);
    let mut steps = [0; MOST + 1];
    let mut before = 0;
    for line in (0..buf.lines().min(LOOK)).filter_map(|n| buf.line_chars(n)) {
        let start = buf.slice(line.start..line.end.min(line.start + PIECE));
        let text = start.trim_start_matches(' ');
        // an empty line says nothing of the ones around it
        if text.trim().is_empty() {
            continue;
        }
        let deep = start.len() - text.len();
        if text.starts_with('\t') {
            tabs += 1;
            continue;
        }
        if deep >= 2 {
            spaces += 1;
            least = least.min(deep);
        }
        let step = deep.abs_diff(before);
        if (2..=MOST).contains(&step) {
            steps[step] += 1;
        }
        before = deep;
    }
    if tabs > spaces {
        return Some(Indent::Tabs);
    }
    // of two steps that are as many, the smaller one
    let step = (2..=MOST).rev().max_by_key(|n| steps[*n]);
    let step = step.filter(|n| steps[*n] > 0).unwrap_or(least);
    (spaces > 0).then_some(Indent::Spaces(step))
}

/// What a line command does ([`Documents::edit_lines`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LineOp {
    /// One level more at a cursor; with a selection over lines, on those lines.
    Tab,
    /// One level more, or one less, on each line.
    Indent,
    Outdent,
    Delete,
    MoveUp,
    MoveDown,
    /// The lines again: the cursors stay in the upper ones, or go to the lower ones.
    CopyUp,
    CopyDown,
    /// The next line comes to the end of this one, or this one goes to the end of the line before.
    Join,
    JoinAbove,
    /// A new line below, or above, and the cursor there.
    OpenBelow,
    OpenAbove,
    /// Exchanges of the letters, the words or the lines at the cursors.
    SwapLetters,
    SwapWords,
    SwapLines,
    Upper,
    Lower,
    Capital,
}

impl LineOp {
    /// Each one with the command that does it.
    const COMMANDS: [(&'static str, LineOp); 18] = [
        ("edit.tab", LineOp::Tab),
        ("edit.indent", LineOp::Indent),
        ("edit.outdent", LineOp::Outdent),
        ("edit.delete-line", LineOp::Delete),
        ("edit.move-line-up", LineOp::MoveUp),
        ("edit.move-line-down", LineOp::MoveDown),
        ("edit.copy-line-up", LineOp::CopyUp),
        ("edit.copy-line-down", LineOp::CopyDown),
        ("edit.join-lines", LineOp::Join),
        ("edit.join-line-above", LineOp::JoinAbove),
        ("edit.insert-line-below", LineOp::OpenBelow),
        ("edit.insert-line-above", LineOp::OpenAbove),
        ("edit.swap-letters", LineOp::SwapLetters),
        ("edit.swap-words", LineOp::SwapWords),
        ("edit.swap-lines", LineOp::SwapLines),
        ("edit.upper", LineOp::Upper),
        ("edit.lower", LineOp::Lower),
        ("edit.capital", LineOp::Capital),
    ];

    /// What the command `id` does.
    pub fn of_command(id: &str) -> Option<LineOp> {
        let mut all = LineOp::COMMANDS.iter();
        all.find(|(name, _)| *name == id).map(|(_, op)| *op)
    }

    /// What the journal says that made it: a line that is deleted is a deletion as one by a key is.
    fn made(self) -> Made {
        if self == LineOp::Delete {
            return Made::Deleted;
        }
        let mut all = LineOp::COMMANDS.iter();
        let id = all.find(|(_, op)| *op == self).map(|(name, _)| *name);
        id.map_or(Made::Other, |id| Made::Command(id.to_owned()))
    }
}

impl Body<'_> {
    /// The first char from FROM, before END, that is no blank.
    pub(super) fn text_from(&self, from: usize, end: usize) -> usize {
        let mut at = from;
        while at < end {
            let piece = self.buf.slice(at..end.min(at + PIECE));
            let blanks = piece.chars().take_while(|c| matches!(c, ' ' | '\t'));
            let n = blanks.count();
            at += n;
            if n < piece.chars().count() {
                break;
            }
        }
        at
    }

    /// The blanks that LINE starts with, not past END.
    pub(super) fn lead(&self, line: usize, end: usize) -> String {
        let start = self.range(line).start;
        let end = end.min(self.end_of(line));
        self.buf.slice(start..self.text_from(start, end))
    }

    /// The text of LINE, without its end.
    pub(super) fn line_text(&self, line: usize) -> String {
        self.buf.slice(self.range(line).start..self.end_of(line))
    }

    /// The char right before AT, and the one there.
    fn around(&self, at: Range<usize>) -> (Option<char>, Option<char>) {
        let len = self.buf.len_chars();
        let one = |c: usize| self.buf.slice(c..c + 1).chars().next();
        (
            at.start.checked_sub(1).and_then(one),
            (at.end < len).then(|| one(at.end)).flatten(),
        )
    }

    /// The lines of S, the first and the last: a selection that ends at the start of a line does not take that line.
    fn lines_of(&self, s: &Sel) -> (usize, usize) {
        let r = s.range();
        let (first, last) = (self.line_of(r.start), self.line_of(r.end));
        if last > first && self.range(last).start == r.end {
            (first, last - 1)
        } else {
            (first, last)
        }
    }

    /// The lines of SELS from the top, each one once. Blocks that touch are one block with TOUCHING.
    fn blocks(&self, sels: &[Sel], touching: bool) -> Vec<(usize, usize)> {
        let mut all: Vec<(usize, usize)> = sels.iter().map(|s| self.lines_of(s)).collect();
        all.sort_unstable();
        let mut out: Vec<(usize, usize)> = Vec::new();
        for (first, last) in all {
            match out.last_mut() {
                Some(b) if first <= b.1 + usize::from(touching) => b.1 = b.1.max(last),
                _ => out.push((first, last)),
            }
        }
        out
    }
}

/// Where the places of a text are after EDITS, which are from the top and do not overlap.
pub(super) struct Moved<'a> {
    edits: &'a [Edit],
    /// How far the text after each edit moves.
    sum: Vec<isize>,
}

impl<'a> Moved<'a> {
    pub(super) fn by(edits: &'a [Edit]) -> Moved<'a> {
        let mut all = 0;
        let sum = edits.iter().map(|e| {
            all += e.ins.chars().count() as isize - e.del as isize;
            all
        });
        Moved {
            sum: sum.collect(),
            edits,
        }
    }

    /// Where P is. A place where text comes in is after that text with AFTER; one in a text that goes is at its start.
    pub(super) fn at(&self, p: usize, after: bool) -> usize {
        let i = self
            .edits
            .partition_point(|e| e.at + e.del < p || (e.at + e.del == p && (e.del > 0 || after)));
        let base = i.checked_sub(1).map_or(0, |i| self.sum[i]);
        let p = self.edits.get(i).map_or(p, |e| p.min(e.at));
        p.saturating_add_signed(base)
    }

    /// Where S is: text that comes in at its start or its end is outside of it at the start, and inside at the end.
    pub(super) fn sel(&self, s: &Sel) -> Sel {
        if s.is_empty() {
            return Sel::caret(self.at(s.head, true));
        }
        let r = s.range();
        turned(s, self.at(r.start, false), self.at(r.end, true))
    }
}

/// A selection from START to END with its cursor at the side that S has it.
pub(super) fn turned(s: &Sel, start: usize, end: usize) -> Sel {
    let (anchor, head) = if s.head < s.anchor {
        (end, start)
    } else {
        (start, end)
    };
    Sel { anchor, head }
}

pub(super) fn step(edits: Vec<Edit>, after: Vec<Sel>) -> Option<Typed> {
    (!edits.is_empty()).then_some(Typed {
        edits,
        after,
        how: How::Make,
        made: Made::Other,
    })
}

fn put(at: usize, ins: String) -> Edit {
    Edit { at, del: 0, ins }
}

fn drop_chars(r: Range<usize>) -> Edit {
    Edit {
        at: r.start,
        del: r.len(),
        ins: String::new(),
    }
}

/// The lines of SELS as comments, or with every one a comment already as text again. With the sign LINE it goes before
/// each line that has text, at the smallest indent of them; with only the signs BLOCK they go round each block of lines.
fn commented(
    body: &Body<'_>,
    sels: &[Sel],
    line: Option<&str>,
    block: Option<(&str, &str)>,
) -> Option<Typed> {
    let mut edits = Vec::new();
    let blocks = body.blocks(sels, true);
    // of each line with text: where its text starts, its end, and its indent
    let text = |l: usize| {
        let (start, end) = (body.range(l).start, body.end_of(l));
        let at = body.text_from(start, end);
        (at < end).then_some((at, end, at - start))
    };
    if let Some(sign) = line {
        let lines: Vec<(usize, usize, usize)> = blocks
            .iter()
            .flat_map(|(a, b)| (*a..=*b).filter_map(text))
            .collect();
        let n = sign.chars().count();
        let starts = |at: usize, end: usize| body.buf.slice(at..end.min(at + n)) == sign;
        if lines.iter().all(|(at, end, _)| starts(*at, *end)) {
            for (at, end, _) in lines {
                let blank = at + n < end && body.buf.slice(at + n..at + n + 1) == " ";
                edits.push(drop_chars(at..at + n + usize::from(blank)));
            }
        } else {
            let indent = lines.iter().map(|l| l.2).min()?;
            for (at, _, own) in lines {
                edits.push(put(at - own + indent, format!("{sign} ")));
            }
        }
    } else if let Some((open, close)) = block {
        let (n, m) = (open.chars().count(), close.chars().count());
        for (a, b) in blocks {
            let lines: Vec<(usize, usize, usize)> = (a..=b).filter_map(text).collect();
            let (Some(first), Some(last)) = (lines.first(), lines.last()) else {
                continue;
            };
            let (from, to) = (first.0, last.1);
            let inside = to >= from + n + m
                && body.buf.slice(from..from + n) == open
                && body.buf.slice(to - m..to) == close;
            if inside {
                let blank_in = body.buf.slice(from + n..from + n + 1) == " ";
                let blank_out = to - m > from + n + 1 && body.buf.slice(to - m - 1..to - m) == " ";
                edits.push(drop_chars(from..from + n + usize::from(blank_in)));
                edits.push(drop_chars(to - m - usize::from(blank_out)..to));
            } else {
                edits.push(put(from, format!("{open} ")));
                edits.push(put(to, format!(" {close}")));
            }
        }
    }
    let moved = Moved::by(&edits);
    let after = sels.iter().map(|s| moved.sel(s)).collect();
    step(edits, after)
}

impl Documents {
    /// Comment the lines of view V's selections, or take their comment signs away: one step.
    pub fn toggle_comment(
        &mut self,
        b: &saman::Blocking,
        e: &mut Engine,
        v: Obj<ViewModel>,
        line: Option<&str>,
        block: Option<(&str, &str)>,
    ) -> villa::Result<()> {
        self.step_view(b, e, v, |d, sels| {
            let typed = commented(&Body::of(d), sels, line, block)?;
            Some(typed.made_as(Made::Command("edit.toggle-comment".to_owned())))
        })
    }
}

/// Enter at each of SELS: the new line has the blanks that the line before starts with. After an opening bracket with its
/// closing one next to it there is a line of one level more, where the cursor goes; with nothing after it in the line, the
/// new line has one level more. A line that has only blanks keeps none of them.
pub(super) fn new_line(d: &Document, sels: &[Sel]) -> Option<Typed> {
    let body = Body::of(d);
    let end = line_ending(d.buffer());
    let unit = Unit::of(d);
    let mut order: Vec<usize> = (0..sels.len()).collect();
    order.sort_by_key(|i| sels[*i].range().start);
    let mut edits: Vec<Edit> = Vec::with_capacity(sels.len());
    // how much of what came in is after the cursor
    let mut tails = vec![0; sels.len()];
    for i in order {
        let r = sels[i].range();
        let line = body.line_of(r.start);
        let (start, stop) = (body.range(line).start, body.end_of(line));
        let lead = body.lead(line, r.start);
        let mut ins = format!("{end}{lead}");
        let (before, next) = body.around(r.clone());
        let deeper = || unit.fill(unit.cols(&lead, 0));
        match (before, next) {
            (Some('('), Some(')')) | (Some('['), Some(']')) | (Some('{'), Some('}')) => {
                ins.push_str(&deeper());
                let tail = format!("{end}{lead}");
                tails[i] = tail.chars().count();
                ins.push_str(&tail);
            }
            (Some('(' | '[' | '{'), None | Some('\n' | '\r')) => ins.push_str(&deeper()),
            _ => {}
        }
        // the blanks before the cursor go when the line has nothing else; another cursor in it may have taken a part
        let done = edits.last().map_or(0, |e| e.at + e.del);
        let at = if r.is_empty() && body.text_from(start, stop) == stop {
            start.max(done)
        } else {
            r.start
        };
        edits.push(Edit {
            at,
            del: r.end - at,
            ins,
        });
    }
    let moved = Moved::by(&edits);
    let after = sels
        .iter()
        .zip(&tails)
        .map(|(s, tail)| Sel::caret(moved.at(s.range().end, true) - tail))
        .collect();
    step(edits, after)
}

/// Tab at SELS: a selection over lines indents them; else a level comes in at the cursor, in the place of what is selected.
fn tab(d: &Document, sels: &[Sel]) -> Option<Typed> {
    let body = Body::of(d);
    let unit = Unit::of(d);
    let over = |s: &Sel| {
        let r = s.range();
        body.line_of(r.start) != body.line_of(r.end)
    };
    let wide: Vec<Sel> = sels.iter().filter(|s| over(s)).copied().collect();
    let mut edits = deeper(&body, &body.blocks(&wide, false), unit);
    let mut here: Vec<Range<usize>> = sels.iter().filter(|s| !over(s)).map(Sel::range).collect();
    here.sort_by_key(|r| r.start);
    // the column of a cursor goes on from the one before it in the same line, with what came in there: a long line is read
    // once
    let mut seen: (usize, usize, u32) = (usize::MAX, 0, 0);
    for r in here {
        let line = body.line_of(r.start);
        if seen.0 != line {
            seen = (line, body.range(line).start, 0);
        }
        let ins = match unit.indent {
            Indent::Tabs => "\t".to_owned(),
            Indent::Spaces(n) => {
                let part = d.buffer().slice(seen.1..r.start);
                let col = skuggsja::tabs::cols_from(&part, seen.2, d.tab());
                let ins = unit.fill(col as usize);
                seen = (line, r.end, (col as usize / n * n + n) as u32);
                ins
            }
        };
        edits.push(Edit {
            at: r.start,
            del: r.len(),
            ins,
        });
    }
    edits.sort_by_key(|e| e.at);
    let moved = Moved::by(&edits);
    let after = sels
        .iter()
        .map(|s| {
            if over(s) {
                moved.sel(s)
            } else {
                Sel::caret(moved.at(s.range().end, true))
            }
        })
        .collect();
    let how = if wide.is_empty() && sels.iter().all(Sel::is_empty) {
        How::Grow(Grow::Type)
    } else {
        How::Make
    };
    Some(Typed {
        how,
        ..step(edits, after)?
    })
}

/// One level more on each line of BLOCKS that has a text.
fn deeper(body: &Body<'_>, blocks: &[(usize, usize)], unit: Unit) -> Vec<Edit> {
    let lines = blocks.iter().flat_map(|b| b.0..=b.1);
    lines
        .filter_map(|l| {
            let start = body.range(l).start;
            let end = body.end_of(l);
            let text = body.text_from(start, end);
            let lead = body.buf.slice(start..text);
            // spaces before a tab would be a part of it: they come after
            let at = if unit.indent != Indent::Tabs && lead.contains('\t') {
                text
            } else {
                start
            };
            (text < end).then(|| put(at, unit.fill(unit.cols(&lead, 0))))
        })
        .collect()
}

/// One level less on each line of BLOCKS that starts with a blank.
fn less_deep(body: &Body<'_>, blocks: &[(usize, usize)], unit: Unit) -> Vec<Edit> {
    let level = unit.level();
    let lines = blocks.iter().flat_map(|b| b.0..=b.1);
    lines
        .filter_map(|l| {
            let start = body.range(l).start;
            let text = body.text_from(start, body.end_of(l));
            let lead = body.buf.slice(start..text);
            let cols = unit.cols(&lead, 0);
            let to = cols.checked_sub(1)? / level * level;
            // the blanks before the column TO stay; spaces come for a tab that goes over it
            let mut at = 0;
            let mut kept = 0;
            for c in lead.chars() {
                let next = unit.cols(c.encode_utf8(&mut [0; 4]), at);
                if next > to {
                    break;
                }
                (at, kept) = (next, kept + 1);
            }
            Some(Edit {
                at: start + kept,
                del: text - start - kept,
                ins: " ".repeat(to - at),
            })
        })
        .collect()
}

/// The lines of SELS go. Each cursor is in the line that comes in their place, as far along as it was.
fn delete(body: &Body<'_>, sels: &[Sel]) -> Option<Typed> {
    let blocks = body.blocks(sels, true);
    let edits: Vec<Edit> = blocks
        .iter()
        .map(|&(a, b)| {
            drop_chars(if b + 1 < body.lines {
                body.range(a).start..body.range(b + 1).start
            } else if a > 0 {
                body.end_of(a - 1)..body.end_of(b)
            } else {
                body.range(a).start..body.end_of(b)
            })
        })
        .filter(|e| e.del > 0)
        .collect();
    let moved = Moved::by(&edits);
    let after = sels
        .iter()
        .map(|s| {
            let line = body.line_of(s.head);
            let col = s.head - body.range(line).start;
            let at = blocks.partition_point(|b| b.1 < line);
            let to = match blocks.get(at) {
                // the cursor of a selection may be at the start of a line that stays
                Some(b) if b.0 > line => line,
                None => line,
                Some(b) if b.1 + 1 < body.lines => b.1 + 1,
                Some(b) => b.0.saturating_sub(1),
            };
            let r = body.range(to).start..body.end_of(to);
            Sel::caret(moved.at((r.start + col).min(r.end), true))
        })
        .collect();
    step(edits, after)
}

/// The lines of SELS change places with the line before them (UP), or with the one after them. A block at the end of the
/// text that it would pass stays.
fn shift(body: &Body<'_>, sels: &[Sel], up: bool) -> Option<Typed> {
    let mut edits = Vec::new();
    // for each block that moves: its last line, and how much is between its end and the line after it then
    let mut ends: Vec<(usize, usize)> = Vec::new();
    for (a, b) in body.blocks(sels, true) {
        let (first, last) = (body.range(a).start, body.end_of(b));
        if up && a > 0 {
            let ending = body.buf.slice(body.end_of(a - 1)..first);
            ends.push((b, ending.chars().count()));
            let text = format!("{ending}{}", body.line_text(a - 1));
            edits.push(drop_chars(body.range(a - 1).start..first));
            edits.push(put(last, text));
        } else if !up && b + 1 < body.lines {
            let next = body.range(b + 1).start;
            let text = format!("{}{}", body.line_text(b + 1), body.buf.slice(last..next));
            let end = body.end_of(b + 1);
            let after = if b + 2 < body.lines {
                body.range(b + 2).start - end
            } else {
                0
            };
            ends.push((b, after));
            edits.push(put(first, text));
            edits.push(drop_chars(last..end));
        }
    }
    let moved = Moved::by(&edits);
    let place = |s: &Sel, p: usize| {
        let line = body.lines_of(s).1;
        let last = body.end_of(line);
        let block = ends.partition_point(|e| e.0 < line);
        match ends.get(block) {
            // the start of the line after the block stays the start of the line after it
            Some(e) if p > last && e.0 == line => moved.at(last, !up) + e.1,
            _ => moved.at(p, !up),
        }
    };
    let after = sels
        .iter()
        .map(|s| Sel {
            anchor: place(s, s.anchor),
            head: place(s, s.head),
        })
        .collect();
    step(edits, after)
}

/// The lines of SELS are there twice. The cursors stay in the upper ones (UP), or go to the lower ones.
fn copy(d: &Document, body: &Body<'_>, sels: &[Sel], up: bool) -> Option<Typed> {
    let ending = line_ending(d.buffer());
    let edits: Vec<Edit> = body
        .blocks(sels, false)
        .into_iter()
        .map(|(a, b)| {
            let (first, last) = (body.range(a).start, body.end_of(b));
            let text = body.buf.slice(first..last);
            if up {
                put(last, format!("{ending}{text}"))
            } else {
                put(first, format!("{text}{ending}"))
            }
        })
        .collect();
    let moved = Moved::by(&edits);
    let place = |s: &Sel, p: usize| {
        let last = body.end_of(body.lines_of(s).1);
        // the start of the line after the lines stays the start of the line after them: another cursor's copy may be there
        if p > last {
            moved.at(last, !up) + if up { ending.len() } else { p - last }
        } else {
            moved.at(p, !up)
        }
    };
    let after = sels
        .iter()
        .map(|s| Sel {
            anchor: place(s, s.anchor),
            head: place(s, s.head),
        })
        .collect();
    step(edits, after)
}

/// The lines of SELS become one line; a line alone takes the next one, or with ABOVE goes to the end of the one before. One
/// blank is between two texts, and the cursor is where they meet.
fn join(body: &Body<'_>, sels: &[Sel], above: bool) -> Option<Typed> {
    // the lines whose end goes
    let of = |s: &Sel| {
        let (a, b) = body.lines_of(s);
        if a < b {
            a..b
        } else if above {
            a.saturating_sub(1)..a
        } else {
            a..(a + 1).min(body.lines - 1)
        }
    };
    let mut ends: Vec<usize> = sels.iter().flat_map(of).collect();
    ends.sort_unstable();
    ends.dedup();
    let has_text = |line: usize| {
        let r = body.range(line).start..body.end_of(line);
        (body.text_from(r.start, r.end) < r.end).then_some(r.end)
    };
    // whether the text before ends with a blank
    let open = |end: usize| !matches!(body.around(end..end).0, None | Some(' ' | '\t'));
    let mut edits = Vec::with_capacity(ends.len());
    let mut before = (usize::MAX, false);
    for &l in &ends {
        if before.0 != l {
            before = (l, has_text(l).is_some_and(open));
        }
        let next = body.range(l + 1).start..body.end_of(l + 1);
        let text = has_text(l + 1);
        edits.push(Edit {
            at: body.end_of(l),
            del: body.text_from(next.start, next.end) - body.end_of(l),
            ins: if text.is_some() && before.1 {
                " ".to_owned()
            } else {
                String::new()
            },
        });
        before = (l + 1, text.map_or(before.1, open));
    }
    let moved = Moved::by(&edits);
    let after = sels
        .iter()
        .map(|s| match of(s).last() {
            Some(l) if s.is_empty() => Sel::caret(moved.at(body.end_of(l), false)),
            _ => moved.sel(s),
        })
        .collect();
    step(edits, after)
}

/// A new line above the line of each cursor (UP), or below it, with the blanks that the line starts with.
fn open(d: &Document, body: &Body<'_>, sels: &[Sel], up: bool) -> Option<Typed> {
    let ending = line_ending(d.buffer());
    let mut lines: Vec<usize> = sels.iter().map(|s| body.line_of(s.head)).collect();
    lines.sort_unstable();
    lines.dedup();
    let lead = |l: usize| body.lead(l, usize::MAX);
    let edits: Vec<Edit> = lines
        .into_iter()
        .map(|l| {
            if up {
                put(body.range(l).start, format!("{}{ending}", lead(l)))
            } else {
                put(body.end_of(l), format!("{ending}{}", lead(l)))
            }
        })
        .collect();
    let moved = Moved::by(&edits);
    let after = sels
        .iter()
        .map(|s| {
            let l = body.line_of(s.head);
            Sel::caret(if up {
                moved.at(body.range(l).start, false) + lead(l).chars().count()
            } else {
                moved.at(body.end_of(l), true)
            })
        })
        .collect();
    step(edits, after)
}

/// The step of OP at SELS; none when it changes nothing.
fn edit(d: &Document, sels: &[Sel], op: LineOp) -> Option<Typed> {
    let body = Body::of(d);
    match op {
        LineOp::Tab => tab(d, sels),
        LineOp::Indent | LineOp::Outdent => {
            let unit = Unit::of(d);
            let blocks = body.blocks(sels, true);
            let edits = if op == LineOp::Indent {
                deeper(&body, &blocks, unit)
            } else {
                less_deep(&body, &blocks, unit)
            };
            let moved = Moved::by(&edits);
            let after = sels.iter().map(|s| moved.sel(s)).collect();
            step(edits, after)
        }
        LineOp::Delete => delete(&body, sels),
        LineOp::MoveUp | LineOp::MoveDown => shift(&body, sels, op == LineOp::MoveUp),
        LineOp::CopyUp | LineOp::CopyDown => copy(d, &body, sels, op == LineOp::CopyUp),
        LineOp::Join | LineOp::JoinAbove => join(&body, sels, op == LineOp::JoinAbove),
        LineOp::OpenBelow | LineOp::OpenAbove => open(d, &body, sels, op == LineOp::OpenAbove),
        LineOp::SwapLetters => by_text::swap_letters(&body, sels),
        LineOp::SwapWords => by_text::swap_words(&body, sels),
        LineOp::SwapLines => shift(&body, sels, true),
        LineOp::Upper => by_text::case(&body, sels, Case::Upper),
        LineOp::Lower => by_text::case(&body, sels, Case::Lower),
        LineOp::Capital => by_text::case(&body, sels, Case::Capital),
    }
}

impl Documents {
    /// OP on the lines of the user's cursors in view V, as one step.
    pub fn edit_lines(
        &mut self,
        b: &saman::Blocking,
        e: &mut Engine,
        v: Obj<ViewModel>,
        op: LineOp,
    ) -> villa::Result<()> {
        self.step_view(b, e, v, |d, sels| {
            Some(edit(d, sels, op)?.made_as(op.made()))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn indent(text: &str) -> Option<Indent> {
        indent_of(&Buffer::from_bytes(text.as_bytes()))
    }

    #[test]
    fn the_indent_is_the_step_of_most_lines() {
        // a comment's aligned line is not a level
        let c = "f {\n    a\n}\n/* b\n   c\n*/\ng {\n    d\n        e\n}\n";
        assert_eq!(indent(c), Some(Indent::Spaces(4)));
        assert_eq!(
            indent("  a\n    b\n      c\n   d\n"),
            Some(Indent::Spaces(2))
        );
        // one line with a tab in a file of spaces
        assert_eq!(
            indent("a\n  b\n  c\n\td\n"),
            Some(Indent::Spaces(2)),
            "a tab"
        );
        assert_eq!(indent("a\n\tb\n\t\tc\n  d\n"), Some(Indent::Tabs));
        // every line as deep: that is all there is to tell from
        assert_eq!(
            indent("            a\n            b\n"),
            Some(Indent::Spaces(12))
        );
        assert_eq!(indent("a\n      \nb\n"), None, "a line with only blanks");
    }

    #[test]
    fn the_copies_of_two_lines_that_meet_keep_each_cursor_in_its_own() {
        let d = Document::open_bytes(std::path::Path::new("/x"), b"a\nbc\nd", None);
        // the first line with its end, and a cursor in the line after it
        let sels = [Sel { anchor: 0, head: 2 }, Sel::caret(3)];
        let after = |op| edit(&d, &sels, op).map(|t| t.after);
        // "a\na\nbc\nbc\nd"
        let down = [Sel { anchor: 2, head: 4 }, Sel::caret(8)];
        assert_eq!(after(LineOp::CopyDown).as_deref(), Some(&down[..]));
        let up = [Sel { anchor: 0, head: 2 }, Sel::caret(5)];
        assert_eq!(after(LineOp::CopyUp).as_deref(), Some(&up[..]));
    }
}
