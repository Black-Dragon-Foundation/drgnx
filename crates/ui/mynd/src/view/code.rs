//! What a language server's answers need of a view: the place of the cursor, the edits of an answer as one step, and
//! the lines under the problems.

use std::ops::Range;

use kvardi::Lp;

use crate::LpRect;
use mot::Token;
use skjal::How;
use skra::Made;
use tafl::{Engine, Obj};
use vefr::{Anchor, Bias, Buffer, Edit};

use super::ViewModel;
use super::complete::{char_at, is_word};
use crate::host::Documents;
use crate::store::Typed;

/// The most letters of a line that are read to find the word at a cursor.
const LINE_MOST: usize = 4096;

/// About half the width of a letter: a place in a text says the nearer edge of a letter, and this much to the left of
/// the pointer names the letter under it.
const HALF_LETTER: f32 = 3.5;

/// The name that the letter CHAR of BUF is a part of, with the names before it that a dot joins to it (`self.size`).
fn name_at(buf: &Buffer, char: usize) -> Option<String> {
    let range = buf.line_chars(buf.line_of_char(char))?;
    let end = range.end.min(range.start + LINE_MOST);
    let text: Vec<char> = buf.slice(range.start..end).chars().collect();
    let at = char.checked_sub(range.start)?;
    if !text.get(at).is_some_and(|c| is_word(*c)) {
        return None;
    }
    let word_from = |to: usize| to - text[..to].iter().rev().take_while(|c| is_word(**c)).count();
    let mut from = word_from(at);
    while from >= 2 && text[from - 1] == '.' && is_word(text[from - 2]) {
        from = word_from(from - 1);
    }
    let to = at + text[at..].iter().take_while(|c| is_word(**c)).count();
    Some(text[from..to].iter().collect())
}

/// Where the main cursor of a view is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spot {
    pub line: usize,
    /// Bytes of UTF-8 in the line.
    pub column: usize,
    /// The word at the cursor, when there is one.
    pub word: Option<String>,
    /// The version of the text.
    pub version: u64,
}

/// A problem of a text: a range as lines and columns in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mark {
    pub line: usize,
    pub column: usize,
    pub end_line: usize,
    pub end_column: usize,
    pub error: bool,
}

/// A problem as it follows the edits of its text.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Marked {
    pub from: Anchor,
    pub to: Anchor,
    pub colour: Token,
}

fn range_of(buf: &Buffer, m: &Mark) -> Option<Range<usize>> {
    let from = char_at(buf, m.line, m.column)?;
    Some(from..char_at(buf, m.end_line, m.end_column)?.max(from))
}

impl Documents {
    fn buffer_of<R>(&self, v: Obj<ViewModel>, f: impl FnOnce(&Buffer) -> R) -> Option<R> {
        let p = self.text.panes.get(&v.key())?;
        let st = self.text.store.state();
        Some(f(st.docs.get(st.view(p.n).ok()?.doc).ok()?.buffer()))
    }

    /// The view whose text is under AT of window WINDOW, the name there, the version of the text, and the row that the
    /// name stands in (from the name's side of the pointer): none beside a name.
    pub fn name_under(
        &mut self,
        window: u64,
        (x, y): (Lp, Lp),
    ) -> Option<(Obj<ViewModel>, String, u64, LpRect)> {
        let (_, v) = self.view_under(window, (x, y))?;
        let seen = self.text.panes.get(&v.key())?.seen?;
        let x = Lp(x.0 - HALF_LETTER);
        if x.0 < seen.x {
            return None;
        }
        let point = self.view_point(v, (x, y))?;
        let (name, version) = self.on_text(v, |t| {
            let char = t.map.to_buffer(t.buf, point);
            name_at(t.buf, char).map(|name| (name, t.buf.local_version()))
        })??;
        let row = ((y.0 - seen.y + seen.up) / seen.line_h.max(1.0)).floor();
        let top = seen.y - seen.up + row * seen.line_h;
        let line = LpRect::new(x, Lp(top), Lp(1.0), Lp(seen.line_h));
        Some((v, name, version, line))
    }

    /// Where the main cursor of view V is.
    pub fn spot(&self, v: Obj<ViewModel>) -> Option<Spot> {
        let by = self.user_writer();
        let head = self.cursors_of(v, by).ok()?.first()?.head;
        self.buffer_of(v, |buf| {
            let line = buf.line_of_char(head);
            let range = buf.line_chars(line)?;
            let near = range.start..range.end.min(range.start + LINE_MOST).max(head);
            let text: Vec<char> = buf.slice(near).chars().collect();
            let at = (head - range.start).min(text.len());
            let from = at - text[..at].iter().rev().take_while(|c| is_word(**c)).count();
            let to = at + text[at..].iter().take_while(|c| is_word(**c)).count();
            Some(Spot {
                line,
                column: buf.slice(range.start..head).len(),
                word: (from < to).then(|| text[from..to].iter().collect()),
                version: buf.local_version(),
            })
        })?
    }

    /// The language of the text of view V, by the name of its pack.
    pub fn language_of(&self, v: Obj<ViewModel>) -> Option<String> {
        let p = self.text.panes.get(&v.key())?;
        let st = self.text.store.state();
        let doc = st.docs.get(st.view(p.n).ok()?.doc).ok()?;
        Some(doc.language.0.clone())
    }

    /// The mark of the text of view V, as `eitri::text_mark` names a text.
    pub fn text_mark(&self, v: Obj<ViewModel>) -> Option<String> {
        self.buffer_of(v, |buf| {
            let text: String = buf.slice(0..buf.len_chars()).chars().collect();
            eitri::text_mark(&text)
        })
    }

    /// The column in characters of byte COLUMN of LINE of view V; 0 when there is no such place.
    pub fn column_chars(&self, v: Obj<ViewModel>, line: usize, column: usize) -> usize {
        let found = self.buffer_of(v, |buf| {
            let start = buf.line_chars(line)?.start;
            Some(char_at(buf, line, column)?.saturating_sub(start))
        });
        found.flatten().unwrap_or_default()
    }

    /// The EDITS of a server, made for the text of view V as VERSION has it, are one step of the user. False, and
    /// nothing changes, when the text is another one now or an edit does not fit it.
    pub fn apply_edits(
        &mut self,
        b: &saman::Blocking,
        e: &mut Engine,
        v: Obj<ViewModel>,
        version: u64,
        edits: &[(Mark, String)],
    ) -> villa::Result<bool> {
        let made: Option<Option<Vec<Edit>>> = self.buffer_of(v, |buf| {
            let same = buf.local_version() == version;
            let mut all = edits
                .iter()
                .map(|(m, text)| {
                    let range = range_of(buf, m)?;
                    Some(Edit {
                        at: range.start,
                        del: range.len(),
                        ins: super::edit::with_endings(buf, text),
                    })
                })
                .collect::<Option<Vec<_>>>()?;
            // two edits at one place keep their order
            all.sort_by_key(|x| x.at);
            let meet = all.windows(2).any(|w| w[0].at + w[0].del > w[1].at);
            (same && !meet).then_some(all)
        });
        let Some(Some(edits)) = made else {
            return Ok(false);
        };
        let by = self.user_writer();
        let at = self.cursors_of(v, by)?;
        self.end_step(v);
        self.step_view(b, e, v, |d, _| {
            let len = d.buffer().len_chars();
            (d.buffer().local_version() == version).then(|| Typed {
                after: super::code::carried(&at, &edits, len),
                edits,
                how: How::Make,
                made: Made::Other,
            })
        })?;
        Ok(true)
    }

    /// The lines under the problems of view V are MARKS from the next frame on.
    pub fn set_problems(&mut self, v: Obj<ViewModel>, marks: &[Mark]) {
        let made = self.buffer_of(v, |buf| {
            let one = |m: &Mark| {
                let range = range_of(buf, m)?;
                // a problem at one place has a line under the letter after it
                let end = range.end.max(range.start + 1).min(buf.len_chars());
                Some(Marked {
                    from: buf.anchor(range.start, Bias::Right),
                    to: buf.anchor(end, Bias::Left),
                    colour: if m.error { Token::Error } else { Token::Warn },
                })
            };
            marks.iter().filter_map(one).collect::<Vec<_>>()
        });
        if let Some(p) = self.text.panes.get_mut(&v.key()) {
            p.problems = made.unwrap_or_default();
        }
    }
}

/// The cursors SELS after EDITS, sorted by their place: each stays in its text, one inside a changed part goes to the
/// start of it. LEN is the text's length before.
fn carried(sels: &[skjal::Sel], edits: &[Edit], len: usize) -> Vec<skjal::Sel> {
    let place = |at: usize| {
        let (mut came, mut gone) = (0, 0);
        for x in edits {
            if x.at + x.del <= at {
                came += x.ins.chars().count();
                gone += x.del;
            } else if x.at < at {
                return x.at + came - gone;
            }
        }
        at.min(len) + came - gone
    };
    sels.iter()
        .map(|s| skjal::Sel::caret(place(s.head)))
        .collect()
}

#[cfg(test)]
mod tests {
    //! test-pattern: unit

    use super::*;

    /// Proves: a cursor stays in its text across the edits of a format, and one inside a changed part goes to its start.
    #[test]
    fn a_cursor_stays_in_its_text() {
        let edit = |at, del, ins: &str| Edit {
            at,
            del,
            ins: ins.to_owned(),
        };
        let edits = [edit(0, 2, "    "), edit(6, 4, "x")];
        let sels: Vec<skjal::Sel> = [1, 4, 8, 12].map(skjal::Sel::caret).to_vec();
        let got: Vec<usize> = carried(&sels, &edits, 20).iter().map(|s| s.head).collect();
        assert_eq!(got, [0, 6, 8, 11]);
    }
}
