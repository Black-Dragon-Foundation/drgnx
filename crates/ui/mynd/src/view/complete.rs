//! What the list of completions asks of a view: the word before the main cursor, the text near it, where it is drawn,
//! and the accept of a row at all cursors.

use std::ops::Range;

use mot::Token;
use skjal::{How, Sel};
use skra::Made;
use skuggsja::Highlights;
use tafl::{Engine, Obj};
use vefr::{Anchor, Bias, Buffer, Edit};

use super::ViewModel;
use super::edit::at_each;
use crate::LpRect;
use crate::host::Documents;
use crate::store::Typed;

/// The most letters of a word before a cursor that are looked at.
const WORD_MOST: usize = 128;

/// The text before the main cursor of a view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Before {
    /// The letters of the word that ends at the cursor; empty after a blank or a sign.
    pub word: String,
    /// The two characters before the word, or what there is of them on the line.
    pub sign: String,
    /// The line of the cursor, and its column in characters.
    pub line: usize,
    pub column: usize,
    /// The lines of the whole text.
    pub lines: usize,
    /// The column of the cursor in bytes of UTF-8, as a language server's answer has it.
    pub bytes: usize,
    /// The text of the line before the cursor, as far as it is read.
    pub head: String,
}

/// An edit that a row brings besides its word (an import): a range as lines and columns in bytes, and its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Besides {
    pub line: usize,
    pub column: usize,
    pub end_line: usize,
    pub end_column: usize,
    pub text: String,
}

/// The char of BUF at byte COLUMN of LINE; none when the line is not there or the byte is inside a letter.
pub(super) fn char_at(buf: &Buffer, line: usize, column: usize) -> Option<usize> {
    let range = buf.line_chars(line)?;
    let text = buf.slice(range.clone());
    Some(range.start + text.get(..column)?.chars().count())
}

/// STEP with the edits of BESIDES, all or none: none of them may meet another one.
fn and_besides(mut step: Typed, buf: &Buffer, sels: &[Sel], besides: &[Besides]) -> Typed {
    let more: Option<Vec<Edit>> = besides
        .iter()
        .map(|x| {
            let at = char_at(buf, x.line, x.column)?;
            let end = char_at(buf, x.end_line, x.end_column)?;
            Some(Edit {
                at,
                del: end.checked_sub(at)?,
                ins: x.text.clone(),
            })
        })
        .collect();
    let Some(more) = more else {
        return step;
    };
    let mut all = step.edits.clone();
    all.extend(more.iter().cloned());
    all.sort_by_key(|x| x.at);
    if all.windows(2).any(|w| w[0].at + w[0].del > w[1].at) {
        return step;
    }
    for (after, before) in step.after.iter_mut().zip(sels) {
        let from = before.range().start;
        let (mut came, mut gone) = (0, 0);
        for x in more.iter().filter(|x| x.at + x.del <= from) {
            came += x.ins.chars().count();
            gone += x.del;
        }
        *after = Sel::caret((after.head + came).saturating_sub(gone));
    }
    step.edits = all;
    step
}

/// A range of a text that follows the edits of it: what is typed at its end goes into it.
#[derive(Clone, Copy, Debug)]
pub struct Held {
    from: Anchor,
    to: Anchor,
}

/// Whether C is a part of a word.
pub fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl Documents {
    /// What stands before the main cursor of view V; none when it has a selection.
    pub fn before_cursor(&self, v: Obj<ViewModel>) -> Option<Before> {
        let p = self.text.panes.get(&v.key())?;
        let st = self.text.store.state();
        let view = st.view(p.n).ok()?;
        let buf = st.docs.get(view.doc).ok()?.buffer();
        let sel = *view.cursors.get(st.me, buf).ok()?.first()?;
        if !sel.is_empty() {
            return None;
        }
        let line = buf.line_of_char(sel.head);
        let start = buf.line_chars(line)?.start;
        let from = start.max(sel.head.saturating_sub(WORD_MOST + 2));
        let near: Vec<char> = buf.slice(from..sel.head).chars().collect();
        let word = near.iter().rev().take_while(|c| is_word(**c)).count();
        let at = near.len() - word;
        Some(Before {
            word: near[at..].iter().collect(),
            sign: near[at.saturating_sub(2)..at].iter().collect(),
            line,
            column: sel.head - start,
            lines: buf.lines(),
            bytes: buf.slice(start..sel.head).len(),
            head: near.iter().collect(),
        })
    }

    /// Whether view V shows a paste that is not in the text yet.
    pub fn previews(&self, v: Obj<ViewModel>) -> bool {
        let pane = self.text.panes.get(&v.key());
        let preview = pane.and_then(|p| p.preview.as_ref());
        preview.is_some_and(|p| !p.is_offer())
    }

    /// Whether the text of the line before the cursor is the same at all cursors of view V, and none has a selection.
    pub fn same_before_cursors(&self, v: Obj<ViewModel>) -> bool {
        self.before_each(v).unwrap_or_default()
    }

    fn before_each(&self, v: Obj<ViewModel>) -> Option<bool> {
        let p = self.text.panes.get(&v.key())?;
        let st = self.text.store.state();
        let view = st.view(p.n).ok()?;
        let buf = st.docs.get(view.doc).ok()?.buffer();
        let sels = view.cursors.get(st.me, buf).ok()?;
        let before = |s: &skjal::Sel| {
            let start = buf.line_chars(buf.line_of_char(s.head))?.start;
            let from = start.max(s.head.saturating_sub(WORD_MOST));
            s.is_empty().then(|| buf.slice(from..s.head))
        };
        let first = before(sels.first()?)?;
        Some(sels.iter().all(|s| before(s).as_ref() == Some(&first)))
    }

    /// Whether the word before the main cursor of view V stands in a comment or a string, as the colours know it.
    pub fn in_comment(&self, v: Obj<ViewModel>) -> bool {
        self.word_in_comment(v).unwrap_or_default()
    }

    fn word_in_comment(&self, v: Obj<ViewModel>) -> Option<bool> {
        let n = self.before_cursor(v)?.word.chars().count();
        let p = self.text.panes.get(&v.key())?;
        let st = self.text.store.state();
        let view = st.view(p.n).ok()?;
        let buf = st.docs.get(view.doc).ok()?.buffer();
        let head = view.cursors.get(st.me, buf).ok()?.first()?.head;
        let colours = self.text.highlights.get(&view.doc)?;
        // the sign or the blank before the word, which the parser has read for longer than the letter just typed
        let at = [head.saturating_sub(n + 1), head.saturating_sub(1)];
        Some(at.into_iter().any(|at| {
            let found = colours.spans(at..at + 1);
            found
                .iter()
                .any(|(span, t)| span.contains(&at) && matches!(t, Token::Comment | Token::Str))
        }))
    }

    /// The lines of document ID from FIRST, up to MOST bytes of them, as one text; the number of the first one.
    pub fn text_near(
        &self,
        id: skra::DocId,
        at: usize,
        lines: usize,
        most: usize,
    ) -> Option<(usize, String)> {
        self.text_doc(id, |d| {
            let buf = d.buffer();
            let first = at.saturating_sub(lines / 2);
            let last = first.saturating_add(lines).min(buf.lines());
            let from = buf.line_chars(first)?.start;
            let to = buf.line_chars(last.checked_sub(1)?)?.end;
            // no more characters than bytes may be
            Some((first, buf.slice(from..to.min(from.saturating_add(most)))))
        })
        .ok()?
    }

    /// Where the last frame drew the cursors of view V: the first of them.
    pub fn drawn_caret(&self, v: Obj<ViewModel>) -> Option<LpRect> {
        self.text
            .drawn
            .iter()
            .filter(|(b, _)| self.view_at_block(**b) == Some(v))
            .find_map(|(_, d)| d.caret.or_else(|| d.carets.first().copied()))
    }

    /// The RANGES of view V's text, in characters, held so that they follow its edits.
    pub fn hold(&self, v: Obj<ViewModel>, ranges: &[Range<usize>]) -> Option<Vec<Held>> {
        let p = self.text.panes.get(&v.key())?;
        let st = self.text.store.state();
        let buf = st.docs.get(st.view(p.n).ok()?.doc).ok()?.buffer();
        let held = ranges.iter().map(|r| Held {
            from: buf.anchor(r.start, Bias::Left),
            to: buf.anchor(r.end, Bias::Right),
        });
        Some(held.collect())
    }

    /// Where HELD ranges of view V are now; none when the text no longer knows.
    pub fn held(&self, v: Obj<ViewModel>, held: &[Held]) -> Option<Vec<Range<usize>>> {
        let p = self.text.panes.get(&v.key())?;
        let st = self.text.store.state();
        let buf = st.docs.get(st.view(p.n).ok()?.doc).ok()?.buffer();
        let now = held.iter().map(|h| {
            let from = buf.resolve(&h.from).ok()?;
            Some(from..buf.resolve(&h.to).ok()?.max(from))
        });
        now.collect()
    }

    /// TEXT takes the place of TYPED before each cursor of view V that has it there, and goes in at the others, as one
    /// step of its own.
    pub fn accept_word(
        &mut self,
        b: &saman::Blocking,
        e: &mut Engine,
        v: Obj<ViewModel>,
        typed: &str,
        text: &str,
        besides: &[Besides],
    ) -> villa::Result<()> {
        let n = typed.chars().count();
        self.step_view(b, e, v, |d, sels| {
            let buf = d.buffer();
            let step = at_each(sels, How::Make, |_, s| {
                let has = s.is_empty() && s.head >= n && buf.slice(s.head - n..s.head) == typed;
                let range = if has { s.head - n..s.head } else { s.range() };
                (range, text.to_owned())
            });
            Some(and_besides(step?, buf, sels, besides).made_as(Made::Typed))
        })
    }
}
