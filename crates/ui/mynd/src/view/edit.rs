//! What the user's keys do to the text of a view: typing, erasing, a new line, a paste, a cut, undo and redo. Each one is
//! one step through the one writer (`DocStore::step`), at every one of the user's cursors; the view then shows the cursor.
//! A document that takes no edit refuses with the reason in words (`skjal::DocState::editable`), and nothing changes.

use std::ops::Range;

use skjal::{Document, Grow, How, Sel, Undone};
use tafl::{Engine, Obj, Origin};
use vefr::{Buffer, Edit};

use super::ViewModel;
use super::motion::Body;
use crate::host::Documents;
use crate::store::Typed;

/// The step that puts the text of PUT (by the cursor's place in SELS, and the selection) in place of its range at each of
/// SELS; none when nothing changes. Ranges that meet share what goes. The cursors keep their order.
fn at_each(
    sels: &[Sel],
    how: How,
    mut put: impl FnMut(usize, &Sel) -> (Range<usize>, String),
) -> Option<Typed> {
    let mut order: Vec<usize> = (0..sels.len()).collect();
    order.sort_by_key(|i| sels[*i].anchor.min(sels[*i].head));
    let mut after = sels.to_vec();
    let mut edits = Vec::with_capacity(sels.len());
    // the end of what went, in the text before; and how many chars went and came until there
    let (mut end, mut gone, mut came) = (0, 0, 0);
    for i in order {
        let (range, ins) = put(i, &sels[i]);
        let at = range.start.max(end);
        let del = range.end.max(at) - at;
        let n = ins.chars().count();
        let caret = at - gone + came + n;
        after[i] = Sel {
            anchor: caret,
            head: caret,
        };
        gone += del;
        came += n;
        end = at + del;
        if del > 0 || n > 0 {
            edits.push(Edit { at, del, ins });
        }
    }
    (!edits.is_empty()).then_some(Typed { edits, after, how })
}

fn range_of(s: &Sel) -> Range<usize> {
    s.anchor.min(s.head)..s.anchor.max(s.head)
}

/// The line ending of BUF: that of its first line.
fn line_ending(buf: &Buffer) -> &'static str {
    let end = buf.line_chars(0).map_or(0, |r| r.end);
    if buf.lines() > 1 && end > 0 && buf.slice(end - 1..end) == "\r" {
        "\r\n"
    } else {
        "\n"
    }
}

/// TEXT with the line endings of BUF.
fn with_endings(buf: &Buffer, text: &str) -> String {
    if !text.contains(['\n', '\r']) {
        return text.to_owned();
    }
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    match line_ending(buf) {
        "\n" => text,
        ending => text.replace('\n', ending),
    }
}

impl Documents {
    /// One step of the user in view V, as MAKE gives it; then the view shows the cursor.
    fn step_view(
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
        let total = self.view_doc(v).and_then(|doc| {
            let st = self.text.store.state();
            Ok(super::drawn_lines(st.docs.get(doc)?) as u64)
        });
        // the view may go as far as the text goes now, before a frame draws it
        if let (Ok(total), Some(seen)) = (
            total,
            self.text
                .panes
                .get_mut(&v.key())
                .and_then(|p| p.seen.as_mut()),
        ) {
            seen.total = total;
        }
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
            at_each(sels, how, |_, s| (range_of(s), text.clone()))
        })
    }

    /// A new line at the cursor of view V, with the line ending of the file.
    pub fn new_line(
        &mut self,
        b: &saman::Blocking,
        e: &mut Engine,
        v: Obj<ViewModel>,
    ) -> villa::Result<()> {
        self.type_text(b, e, v, "\n", true)
    }

    /// TEXT comes in at the cursor of view V from the clipboard, as one undo step.
    pub fn paste_text(
        &mut self,
        b: &saman::Blocking,
        e: &mut Engine,
        v: Obj<ViewModel>,
        text: &str,
    ) -> villa::Result<()> {
        self.type_text(b, e, v, text, true)
    }

    /// The selection of view V goes; with none, the character before the cursor (BACK) or the one after it: a whole
    /// grapheme, or a whole line ending.
    pub fn erase(
        &mut self,
        b: &saman::Blocking,
        e: &mut Engine,
        v: Obj<ViewModel>,
        back: bool,
    ) -> villa::Result<()> {
        self.step_view(b, e, v, |d, sels| {
            let body = Body::of(d);
            let how = if sels.iter().any(|s| s.anchor != s.head) {
                How::Make
            } else if back {
                How::Grow(Grow::DeleteBack)
            } else {
                How::Grow(Grow::DeleteForward)
            };
            at_each(sels, how, |_, s| {
                let range = if s.anchor != s.head {
                    range_of(s)
                } else if back {
                    body.left(s.head)..s.head
                } else {
                    s.head..body.right(s.head)
                };
                (range, String::new())
            })
        })
    }

    /// BEFORE and AFTER chars round the cursor of view V go: an input method takes back what it put in.
    pub(super) fn erase_around(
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

    /// The selection of view V goes, and its text is given for the clipboard; none with nothing selected.
    pub fn cut_selection(
        &mut self,
        b: &saman::Blocking,
        e: &mut Engine,
        v: Obj<ViewModel>,
    ) -> villa::Result<Option<String>> {
        self.editable(v)?;
        let text = self.copy_selection(v)?;
        if text.is_some() {
            self.erase(b, e, v, true)?;
        }
        Ok(text)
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

    fn caret(at: usize) -> Sel {
        Sel {
            anchor: at,
            head: at,
        }
    }

    #[test]
    fn a_change_at_each_cursor_moves_the_ones_after_it_and_keeps_their_order() {
        let sels = [caret(9), Sel { anchor: 4, head: 2 }, caret(0)];
        let t =
            at_each(&sels, How::Make, |i, s| (range_of(s), "x".repeat(i + 1))).expect("a change");
        let edits: Vec<(usize, usize, usize)> =
            t.edits.iter().map(|e| (e.at, e.del, e.ins.len())).collect();
        assert_eq!(edits, [(0, 0, 3), (2, 2, 2), (9, 0, 1)]);
        assert_eq!(t.after, [caret(13), caret(7), caret(3)]);
    }

    #[test]
    fn two_cursors_whose_changes_meet_take_each_character_once() {
        // backspace at 2 and 3, and at the start of the text, where nothing goes
        let sels = [caret(0), caret(2), caret(3)];
        let back = |_: usize, s: &Sel| (s.head.saturating_sub(2)..s.head, String::new());
        let t = at_each(&sels, How::Make, back).expect("a change");
        let edits: Vec<(usize, usize)> = t.edits.iter().map(|e| (e.at, e.del)).collect();
        assert_eq!(edits, [(0, 2), (2, 1)]);
        assert_eq!(t.after, [caret(0), caret(0), caret(0)]);
        assert!(at_each(&[caret(0)], How::Make, back).is_none());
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
