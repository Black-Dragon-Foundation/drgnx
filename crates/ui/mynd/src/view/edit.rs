//! What the user's keys do to the text of a view: typing, erasing, a new line, a cut, undo and redo. Each one is
//! one step through the one writer (`DocStore::step`), at every one of the user's cursors; the view then shows the cursor.
//! A document that takes no edit refuses with the reason in words (`skjal::DocState::editable`), and nothing changes.

use std::ops::Range;

use skjal::{Document, Grow, How, Sel, Undone};
use skra::Made;
use tafl::{Engine, Obj, Origin};
use vefr::{Buffer, Edit};

use super::ViewModel;
use super::motion::{Body, Taken};
use crate::host::Documents;
use crate::store::Typed;

/// What a delete key takes when nothing is selected.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Erase {
    /// The character before the cursor, or after it: a whole grapheme, or a whole line ending.
    Back,
    Forward,
    /// Up to the start of the word before the cursor, or to the end of the one after it, in the line; at the end of the
    /// line that is there, its line ending.
    WordBack,
    WordForward,
    /// Up to the end of the line; at the end of it, the line ending.
    LineEnd,
    /// The line of the cursor with its ending, also when a text is selected. The cursor is at the start of the next line.
    Line,
    /// Up to and with the next place of this letter; nothing when it is not there.
    Through(char),
}

/// The step that puts the text of PUT (by the cursor's place in the order of the text, and the selection) in place of its
/// range at each of SELS; none when nothing changes. Ranges that meet share what goes. The cursors keep their order.
pub(super) fn at_each(
    sels: &[Sel],
    how: How,
    mut put: impl FnMut(usize, &Sel) -> (Range<usize>, String),
) -> Option<Typed> {
    let mut order: Vec<usize> = (0..sels.len()).collect();
    order.sort_by_key(|i| sels[*i].range().start);
    let mut after = sels.to_vec();
    let mut edits = Vec::with_capacity(sels.len());
    // the end of what went, in the text before; and how many chars went and came until there
    let (mut end, mut gone, mut came) = (0, 0, 0);
    for (place, i) in order.into_iter().enumerate() {
        let (range, ins) = put(place, &sels[i]);
        let at = range.start.max(end);
        let del = range.end.max(at) - at;
        let n = ins.chars().count();
        after[i] = Sel::caret(at - gone + came + n);
        gone += del;
        came += n;
        end = at + del;
        if del > 0 || n > 0 {
            edits.push(Edit { at, del, ins });
        }
    }
    (!edits.is_empty()).then_some(Typed {
        edits,
        after,
        how,
        made: Made::Other,
    })
}

/// The line ending of BUF: that of its first line.
pub(super) fn line_ending(buf: &Buffer) -> &'static str {
    let end = buf.line_chars(0).map_or(0, |r| r.end);
    if buf.lines() > 1 && end > 0 && buf.slice(end - 1..end) == "\r" {
        "\r\n"
    } else {
        "\n"
    }
}

/// TEXT with the line endings of BUF.
pub(super) fn with_endings(buf: &Buffer, text: &str) -> String {
    if !text.contains(['\n', '\r']) {
        return text.to_owned();
    }
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    match line_ending(buf) {
        "\n" => text,
        ending => text.replace('\n', ending),
    }
}

/// The step that takes away each of SELS in D, and at one with nothing selected what WHAT says; none when nothing goes.
/// A whole line goes with a selection too.
fn erased(d: &Document, sels: &[Sel], what: Erase, how: How) -> Option<Typed> {
    let body = Body::of(d);
    at_each(sels, how, |_, s| {
        let range = if s.is_empty() || what == Erase::Line {
            body.erased(s.head, what)
        } else {
            s.range()
        };
        (range, String::new())
    })
}

impl Documents {
    /// One step of the user in view V, as MAKE gives it; then the view shows the cursor.
    pub(super) fn step_view(
        &mut self,
        b: &saman::Blocking,
        e: &mut Engine,
        v: Obj<ViewModel>,
        make: impl FnOnce(&Document, &[Sel]) -> Option<Typed>,
    ) -> villa::Result<()> {
        let n = self.pane(v)?.n;
        if self.text.store.step(b, n, make)? {
            self.stepped(e, v);
        }
        Ok(())
    }

    /// The text of view V changed by a key: the views over it are told, and V shows its cursor.
    fn stepped(&mut self, e: &mut Engine, v: Obj<ViewModel>) {
        self.follow(e);
        e.write(Origin::User, |w| v.update(w, |m| m.cursors += 1));
        self.end_target(v);
        self.let_go(v);
        self.show_cursor(v);
    }

    /// The user types TEXT in view V: it takes the place of the selection. A run of typing is one undo step; with WHOLE (an
    /// accepted composition) and for a text with a line ending the step stands alone.
    pub fn type_text(
        &mut self,
        b: &saman::Blocking,
        e: &mut Engine,
        v: Obj<ViewModel>,
        text: &str,
        whole: bool,
    ) -> villa::Result<()> {
        self.step_view(b, e, v, |d, sels| {
            let text = with_endings(d.buffer(), text);
            let how = if whole || text.contains('\n') {
                How::Make
            } else {
                How::Grow(Grow::Type)
            };
            Some(at_each(sels, how, |_, s| (s.range(), text.clone()))?.made_as(Made::Typed))
        })
    }

    /// A new line at each cursor of view V, with the line ending of the file and the blanks that its line starts with;
    /// between an opening and a closing bracket, a line of one level more, and the closing bracket on its own line.
    pub fn new_line(
        &mut self,
        b: &saman::Blocking,
        e: &mut Engine,
        v: Obj<ViewModel>,
    ) -> villa::Result<()> {
        self.step_view(b, e, v, |d, sels| {
            Some(super::lines::new_line(d, sels)?.made_as(Made::Typed))
        })
    }

    /// The selections of view V go; with none, what WHAT says of each cursor. A run of deletes of characters to one side is
    /// one undo step; each delete of a word or of the rest of a line is one of its own.
    pub fn erase(
        &mut self,
        b: &saman::Blocking,
        e: &mut Engine,
        v: Obj<ViewModel>,
        what: Erase,
    ) -> villa::Result<()> {
        self.step_view(b, e, v, |d, sels| {
            let how = match what {
                _ if sels.iter().any(|s| !s.is_empty()) => How::Make,
                Erase::Back => How::Grow(Grow::DeleteBack),
                Erase::Forward => How::Grow(Grow::DeleteForward),
                _ => How::Make,
            };
            Some(erased(d, sels, what, how)?.made_as(Made::Deleted))
        })
    }

    /// BEFORE and AFTER chars round the cursor of view V go: an input method takes back what it put in.
    pub fn erase_around(
        &mut self,
        b: &saman::Blocking,
        e: &mut Engine,
        v: Obj<ViewModel>,
        (before, after): (usize, usize),
    ) -> villa::Result<()> {
        self.step_view(b, e, v, |d, sels| {
            let len = d.buffer().len_chars();
            at_each(sels, How::Make, |_, s| {
                let range = s.head.saturating_sub(before)..s.head.saturating_add(after).min(len);
                (range, String::new())
            })
        })
    }

    /// [`Documents::erase`] as an undo step of its own, and the text that went is given: a kill, which no clipboard gets.
    /// None when nothing went.
    pub fn kill(
        &mut self,
        b: &saman::Blocking,
        e: &mut Engine,
        v: Obj<ViewModel>,
        what: Erase,
    ) -> villa::Result<Option<Taken>> {
        let mut taken = None;
        self.step_view(b, e, v, |d, sels| {
            let buf = d.buffer();
            let typed = erased(d, sels, what, How::Make)?;
            let parts = typed.edits.iter().map(|x| buf.slice(x.at..x.at + x.del));
            let line = typed.edits.first().map_or(0, |x| buf.line_of_char(x.at));
            taken = Some(Taken::of(parts.collect(), line));
            Some(typed.made_as(Made::Cut))
        })?;
        Ok(taken)
    }

    /// The selections of view V go, and their text is given for the clipboard; none with nothing selected. A cursor with
    /// nothing selected deletes nothing.
    pub fn cut_selection(
        &mut self,
        b: &saman::Blocking,
        e: &mut Engine,
        v: Obj<ViewModel>,
    ) -> villa::Result<Option<Taken>> {
        self.editable(v)?;
        let taken = self.copy_selection(v)?;
        if taken.is_some() {
            self.step_view(b, e, v, |_, sels| {
                let cut = at_each(sels, How::Make, |_, s| (s.range(), String::new()));
                Some(cut?.made_as(Made::Cut))
            })?;
        }
        Ok(taken)
    }

    /// When the step that the last undo in view V took back was made, when that was before this start.
    pub fn undone_old(&mut self, v: Obj<ViewModel>) -> villa::Result<Option<u64>> {
        let n = self.pane(v)?.n;
        self.text.store.undone_old(n)
    }

    /// Takes back the user's last step in the text of view V, or with REDO brings back the last one that was taken back.
    pub fn undo_text(
        &mut self,
        b: &saman::Blocking,
        e: &mut Engine,
        v: Obj<ViewModel>,
        redo: bool,
    ) -> villa::Result<Undone> {
        let n = self.pane(v)?.n;
        let undone = self.text.store.undo(b, n, redo)?;
        if matches!(undone, Undone::Done(_)) {
            self.stepped(e, v);
        }
        Ok(undone)
    }

    /// EDITS, each at its place in the text of view V as its version VERSION has it, are one step of the user that is MADE.
    /// The cursor goes to the start of the first one. False: the text is another one now, and nothing changes.
    pub fn change_text(
        &mut self,
        b: &saman::Blocking,
        e: &mut Engine,
        v: Obj<ViewModel>,
        version: u64,
        (edits, made): (Vec<Edit>, Made),
    ) -> villa::Result<bool> {
        let mut same = false;
        self.step_view(b, e, v, |d, _| {
            same = d.buffer().local_version() == version;
            let at = edits.iter().map(|x| x.at).min().filter(|_| same)?;
            Some(Typed {
                edits,
                after: vec![Sel::caret(at)],
                how: How::Make,
                made,
            })
        })?;
        Ok(same)
    }

    /// `Refused`, with the reason in words, when the document of view V takes no edit.
    pub fn editable(&self, v: Obj<ViewModel>) -> villa::Result<()> {
        let doc = self.view_doc(v)?;
        self.text.store.doc_state(doc)?.editable()
    }

    /// What the user typed in view V so far is an undo step of its own: a command ran.
    pub fn end_step(&mut self, v: Obj<ViewModel>) {
        let Ok(doc) = self.view_doc(v) else {
            return;
        };
        self.text.store.update(|s| {
            let me = s.me;
            if let Ok(d) = s.docs.get_mut(doc) {
                d.seal(me, true);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_at_each_cursor_moves_the_ones_after_it_and_keeps_their_order() {
        let sels = [Sel::caret(9), Sel { anchor: 4, head: 2 }, Sel::caret(0)];
        let t = at_each(&sels, How::Make, |i, s| (s.range(), "x".repeat(i + 1))).expect("a change");
        let edits: Vec<(usize, usize, usize)> =
            t.edits.iter().map(|e| (e.at, e.del, e.ins.len())).collect();
        assert_eq!(edits, [(0, 0, 1), (2, 2, 2), (9, 0, 3)]);
        assert_eq!(t.after, [Sel::caret(13), Sel::caret(5), Sel::caret(1)]);
    }

    #[test]
    fn two_cursors_whose_changes_meet_take_each_character_once() {
        // backspace at 2 and 3, and at the start of the text, where nothing goes
        let sels = [Sel::caret(0), Sel::caret(2), Sel::caret(3)];
        let back = |_: usize, s: &Sel| (s.head.saturating_sub(2)..s.head, String::new());
        let t = at_each(&sels, How::Make, back).expect("a change");
        let edits: Vec<(usize, usize)> = t.edits.iter().map(|e| (e.at, e.del)).collect();
        assert_eq!(edits, [(0, 2), (2, 1)]);
        assert_eq!(t.after, [Sel::caret(0), Sel::caret(0), Sel::caret(0)]);
        assert!(at_each(&[Sel::caret(0)], How::Make, back).is_none());
    }

    #[test]
    fn a_text_that_comes_in_gets_the_line_endings_of_the_file() {
        let dos = Buffer::from_bytes(b"a\r\nb");
        let unix = Buffer::from_bytes(b"a\nb\r\n");
        for text in ["1\n2\r\n3\r4", "1\r\n2\r\n3\r\n4"] {
            assert_eq!(with_endings(&dos, text), "1\r\n2\r\n3\r\n4");
            assert_eq!(with_endings(&unix, text), "1\n2\n3\n4");
        }
        assert_eq!(line_ending(&Buffer::from_bytes(b"")), "\n");
        assert_eq!(line_ending(&Buffer::from_bytes(b"a\r")), "\n");
    }
}
