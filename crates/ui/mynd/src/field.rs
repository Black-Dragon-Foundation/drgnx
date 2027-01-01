//! Fields: a field writes its state cell directly on a commit; the IME's preedit is display-only (underlined) until it
//! is committed. A focused view takes the same events through the one writer (`crate::view`'s IME).
//!
//! A field has a cursor and a selection ([`Cut`], moved by [`crate::line`]) and its own steps back and forward.
//! [`FieldEdits`] is both. They are keyed by the value: a value that the program wrote since is another one, so the
//! cursor is at its end again and the steps are gone with it; neither can be stale.

use glitnir::geom::Rect;
use kvardi::Lp;
use lykill::Named;
use tafl::{Engine, Origin, State};

use crate::block::{BlockId, Kind};
use crate::host::Documents;
use crate::input::{Handled, TextEv};
use crate::line::{self, Cut, Move, Tweak};

/// The most undo steps a field keeps.
const STEPS: usize = 100;

/// How a field's value changed: a run of one kind is one step.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Change {
    Typed,
    Erased,
    Other,
}

/// One step back: the value and its selection before, and after.
#[derive(Debug)]
struct Step {
    before: (String, Cut),
    after: (String, Cut),
    kind: Change,
}

/// A field's selection and its undo steps.
#[derive(Debug, Default)]
pub(crate) struct FieldEdits {
    /// The selection, and the value it is of.
    at: Option<(String, Cut)>,
    steps: Vec<Step>,
    /// The steps that were taken back, the latest last.
    undone: Vec<Step>,
}

impl FieldEdits {
    /// The cursor and selection in VALUE.
    pub(crate) fn cut(&self, value: &str) -> Cut {
        match &self.at {
            Some((of, cut)) if of == value => *cut,
            _ => Cut::at(value.len()),
        }
    }

    fn put_cut(&mut self, value: &str, cut: Cut) {
        self.at = Some((value.to_owned(), cut));
    }

    /// The value went from BEFORE to AFTER.
    fn note(&mut self, before: (String, Cut), after: (String, Cut), kind: Change) {
        self.undone.clear();
        match self.steps.last_mut() {
            // one run ends where the cursor is moved: the next edit starts where the last one left it
            Some(s) if s.after == before && s.kind == kind && kind != Change::Other => {
                s.after = after;
            }
            Some(s) if s.after.0 != before.0 => {
                // the program wrote the value since: the older steps are of another text
                self.steps = vec![Step {
                    before,
                    after,
                    kind,
                }];
            }
            _ => self.steps.push(Step {
                before,
                after,
                kind,
            }),
        }
        if self.steps.len() > STEPS {
            self.steps.remove(0);
        }
    }
}

impl Documents {
    /// The field that gets what is typed in window WINDOW; none when a view gets it, or nothing does.
    pub fn input_field(&self, window: u64) -> Option<BlockId> {
        self.text_target(window)
            .filter(|b| self.field_state(*b).is_some())
    }

    /// The value of field B.
    pub fn field_value(&self, e: &Engine, b: BlockId) -> Option<String> {
        Some(e.peek(self.field_state(b)?))
    }

    /// The cursor and selection of field B.
    pub fn field_cut(&self, e: &Engine, b: BlockId) -> Option<Cut> {
        let value = self.field_value(e, b)?;
        Some(
            self.inp
                .edits
                .get(&b)
                .map_or_else(|| Cut::at(value.len()), |x| x.cut(&value)),
        )
    }

    /// Whether field B is one of a password.
    pub fn field_secret(&self, b: BlockId) -> bool {
        self.tree.get(b).is_some_and(|n| n.mods.secret)
    }

    /// Whether field B has something selected.
    pub fn field_selected(&self, e: &Engine, b: BlockId) -> bool {
        self.field_cut(e, b).is_some_and(|c| !c.is_empty())
    }

    /// The selected text of field B; none with nothing selected.
    pub fn field_selection(&self, e: &Engine, b: BlockId) -> Option<String> {
        let cut = self.field_cut(e, b).filter(|c| !c.is_empty())?;
        if self.field_secret(b) {
            return None;
        }
        Some(self.field_value(e, b)?[cut.range()].to_owned())
    }

    /// Field B's selection is CUT from now.
    fn field_at(&mut self, e: &Engine, b: BlockId, cut: Cut) {
        if let Some(value) = self.field_value(e, b) {
            self.inp.edits.entry(b).or_default().put_cut(&value, cut);
        }
    }

    /// Select the whole value of field B; false when it has none.
    pub fn field_select_all(&mut self, e: &Engine, b: BlockId) -> bool {
        let Some(end) = self.field_value(e, b).map(|v| v.len()).filter(|n| *n > 0) else {
            return false;
        };
        self.field_at(
            e,
            b,
            Cut {
                anchor: 0,
                head: end,
            },
        );
        true
    }

    /// Move the cursor of field B; EXTEND keeps the other end of the selection. False when it is no field.
    pub fn field_move(&mut self, e: &Engine, b: BlockId, what: Move, extend: bool) -> bool {
        let Some((value, cut)) = self.field_value(e, b).zip(self.field_cut(e, b)) else {
            return false;
        };
        self.field_at(e, b, line::moved(&value, cut, what, extend));
        true
    }

    /// TEXT goes into field B at the cursor, or in place of the selection, as one step.
    pub fn field_insert(&mut self, e: &mut Engine, b: BlockId, text: &str) {
        self.field_put(e, b, text, Change::Other, None);
    }

    /// Exchange or recase the text of field B, as one step.
    pub fn field_tweak(&mut self, e: &mut Engine, b: BlockId, tweak: Tweak) {
        let Some((value, cut)) = self.field_value(e, b).zip(self.field_cut(e, b)) else {
            return;
        };
        let Some((now, after)) = line::tweaked(&value, cut, tweak) else {
            return;
        };
        if now == value {
            self.field_at(e, b, after);
            return;
        }
        let Some(state) = self.field_state(b) else {
            return;
        };
        let x = self.inp.edits.entry(b).or_default();
        x.note((value, cut), (now.clone(), after), Change::Other);
        x.put_cut(&now, after);
        e.write(Origin::User, |w| state.set(w, now));
    }

    /// Delete the selection of field B; false when it has none.
    pub fn field_remove_selection(&mut self, e: &mut Engine, b: BlockId) -> bool {
        if !self.field_selected(e, b) {
            return false;
        }
        self.field_put(e, b, "", Change::Other, None);
        true
    }

    /// Delete the selection of field B, or with none what lies between the cursor and where WHAT would take it.
    pub fn field_erase(&mut self, e: &mut Engine, b: BlockId, what: Move) {
        if self.field_remove_selection(e, b) {
            return;
        }
        let kind = match what {
            Move::Left | Move::Right => Change::Erased,
            _ => Change::Other,
        };
        // the move selects what goes; an undo leaves the cursor where it was, with nothing selected
        let was = self.field_cut(e, b);
        if self.field_move(e, b, what, true) {
            self.field_put(e, b, "", kind, was);
        }
    }

    /// Whether field B has a step to take back.
    pub fn field_can_undo(&self, e: &Engine, b: BlockId) -> bool {
        let value = self.field_value(e, b);
        let last = self.inp.edits.get(&b).and_then(|x| x.steps.last());
        value.zip(last).is_some_and(|(v, s)| v == s.after.0)
    }

    /// Whether field B has a step that was taken back to do again.
    pub fn field_can_redo(&self, e: &Engine, b: BlockId) -> bool {
        let value = self.field_value(e, b);
        let last = self.inp.edits.get(&b).and_then(|x| x.undone.last());
        value.zip(last).is_some_and(|(v, s)| v == s.before.0)
    }

    /// Take the last step of field B back; false when it has none.
    pub fn field_undo(&mut self, e: &mut Engine, b: BlockId) -> bool {
        self.field_can_undo(e, b) && self.field_replay(e, b, true)
    }

    /// Do again what was taken back last in field B; false when there is nothing.
    pub fn field_redo(&mut self, e: &mut Engine, b: BlockId) -> bool {
        self.field_can_redo(e, b) && self.field_replay(e, b, false)
    }

    fn field_replay(&mut self, e: &mut Engine, b: BlockId, back: bool) -> bool {
        let Some(state) = self.field_state(b) else {
            return false;
        };
        let Some(x) = self.inp.edits.get_mut(&b) else {
            return false;
        };
        let step = if back { x.steps.pop() } else { x.undone.pop() };
        let Some(step) = step else {
            return false;
        };
        let (value, cut) = if back {
            step.before.clone()
        } else {
            step.after.clone()
        };
        x.put_cut(&value, cut);
        if back {
            x.undone.push(step);
        } else {
            x.steps.push(step);
        }
        e.write(Origin::User, |w| state.set(w, value));
        true
    }

    /// The one writer of a field's value for what the user does: TEXT in place of the selection.
    /// An undo puts back the selection WAS, or with none the one that TEXT took the place of.
    fn field_put(
        &mut self,
        e: &mut Engine,
        b: BlockId,
        text: &str,
        kind: Change,
        was: Option<Cut>,
    ) {
        let Some((state, before)) = self.field_state(b).zip(self.field_value(e, b)) else {
            return;
        };
        let cut = self.field_cut(e, b).unwrap_or_default();
        let mut value = before.clone();
        value.replace_range(cut.range(), text);
        if value == before {
            return;
        }
        let was = was.unwrap_or(cut);
        let kind = if was.is_empty() { kind } else { Change::Other };
        let after = Cut::at(cut.range().start + text.len());
        // a password has no steps to go back to: they would keep it
        let secret = self.field_secret(b);
        let x = self.inp.edits.entry(b).or_default();
        if !secret {
            x.note((before, was), (value.clone(), after), kind);
        }
        x.put_cut(&value, after);
        e.write(Origin::User, |w| state.set(w, value));
    }

    /// The field under AT in window WINDOW, and the place in its text that AT is nearest to.
    fn field_under(&self, window: u64, at: (Lp, Lp)) -> Option<(BlockId, usize)> {
        let b = self.hit(window, at)?.blocks[0];
        self.field_state(b)?;
        Some((b, self.field_offset(b, at.0)?))
    }

    /// The place in field B's text that the X of the window is nearest to, as the last frame drew it.
    fn field_offset(&self, b: BlockId, x: Lp) -> Option<usize> {
        let stops = self.lay.stops.get(&b)?;
        let near = stops
            .iter()
            .min_by(|a, c| (a.1.0 - x.0).abs().total_cmp(&(c.1.0 - x.0).abs()));
        near.map(|(at, _)| *at)
    }

    /// Whether a field lies at AT of window WINDOW.
    pub fn field_lies_at(&self, window: u64, at: (Lp, Lp)) -> bool {
        self.field_under(window, at).is_some()
    }

    /// The primary button went down on a field at AT of window WINDOW: the COUNT-th press in a row (2 takes the word, 3
    /// the whole value); EXTEND (Shift) keeps the other end. The field has the keys from now; a drag goes to
    /// [`Documents::drag_field`].
    pub fn press_field(
        &mut self,
        e: &Engine,
        window: u64,
        at: (Lp, Lp),
        count: u32,
        extend: bool,
    ) -> Option<BlockId> {
        let (b, off) = self.field_under(window, at)?;
        let value = self.field_value(e, b)?;
        let off = boundary(&value, off);
        let cut = match count {
            _ if extend => Cut {
                anchor: self.field_cut(e, b)?.anchor,
                head: off,
            },
            2 => line::word_at(&value, off),
            3 => Cut {
                anchor: 0,
                head: value.len(),
            },
            _ => Cut::at(off),
        };
        self.choose_block(window, b);
        self.field_at(e, b, cut);
        Some(b)
    }

    /// The held pointer moved to AT: the cursor of field B goes there, the other end stays.
    pub fn drag_field(&mut self, e: &Engine, b: BlockId, at: (Lp, Lp)) {
        let Some((off, cut)) = self.field_offset(b, at.0).zip(self.field_cut(e, b)) else {
            return;
        };
        let off = self.field_value(e, b).map_or(off, |v| boundary(&v, off));
        self.field_at(
            e,
            b,
            Cut {
                anchor: cut.anchor,
                head: off,
            },
        );
    }

    /// Field B's composition in progress (shown underlined, not in its state).
    pub fn preedit(&self, b: BlockId) -> Option<&str> {
        self.inp.preedit.get(&b).map(|(text, _)| text.as_str())
    }

    /// The field that gets what is typed in window WINDOW, and its value; none while what is typed goes to no field.
    pub fn focused_field(&self, e: &Engine, window: u64) -> Option<(BlockId, String)> {
        let b = self.text_target(window)?;
        let state = self.field_state(b)?;
        Some((b, e.peek(state)))
    }

    /// Where the last frame of window WINDOW drew the caret of FIELD (window device px).
    pub fn field_caret(&self, window: u64, field: BlockId) -> Option<Rect> {
        self.lay
            .carets
            .get(&window)
            .filter(|(b, _)| *b == field)
            .map(|(_, r)| *r)
    }

    /// The composition in B, a field or a view, is over: nothing of it stays.
    pub fn drop_preedit(&mut self, b: BlockId) {
        self.inp.preedit.remove(&b);
        if let Some(v) = self.view_at_block(b) {
            self.drop_composing(v);
        }
    }

    /// How many fields hold a composition (a test reads it).
    pub fn preedits(&self) -> usize {
        self.inp.preedit.len()
    }

    /// The state field B edits.
    fn field_state(&self, b: BlockId) -> Option<State<String>> {
        match self.tree.get(b).map(|n| &n.kind) {
            Some(Kind::Input { state }) => Some(*state),
            _ => None,
        }
    }

    /// Text input for window WINDOW's focused field: a preedit is kept aside, a commit is written to the field's
    /// state, a surrounding delete removes chars around the cursor.
    pub fn text_input(
        &mut self,
        b2: &saman::Blocking,
        e: &mut Engine,
        window: u64,
        ev: TextEv,
    ) -> Handled {
        let Some(mut b) = self.focused(window) else {
            return Handled::No;
        };
        // what the user types is for the block that has the focus: the focus stays with it
        self.choose(window);
        if let Some(field) = self.field_of_list(b) {
            let blank = match &ev {
                TextEv::Preedit { text, .. } | TextEv::Commit(text) => text.trim().is_empty(),
                TextEv::DeleteSurrounding { .. } => false,
            };
            if blank {
                return Handled::No;
            }
            self.choose_block(window, field);
            b = field;
        }
        if self.field_state(b).is_none() {
            return self.view_text_input(b2, e, b, ev);
        }
        match ev {
            TextEv::Preedit { text, .. } if text.is_empty() => {
                self.inp.preedit.remove(&b);
            }
            TextEv::Preedit { text, cursor } => {
                let caret = caret_of(&text, cursor);
                self.inp.preedit.insert(b, (text, caret));
            }
            TextEv::Commit(t) => {
                self.inp.preedit.remove(&b);
                self.field_put(e, b, &t, Change::Typed, None);
            }
            TextEv::DeleteSurrounding { before, after } => {
                let Some((s, cut)) = self.field_value(e, b).zip(self.field_cut(e, b)) else {
                    return Handled::Yes;
                };
                let head = cut.head;
                let start = s[..head]
                    .char_indices()
                    .rev()
                    .take(before)
                    .last()
                    .map_or(head, |(i, _)| i);
                let end = s[head..]
                    .char_indices()
                    .nth(after)
                    .map_or(s.len(), |(i, _)| head + i);
                self.field_at(
                    e,
                    b,
                    Cut {
                        anchor: start,
                        head: end,
                    },
                );
                self.field_put(e, b, "", Change::Erased, Some(cut));
            }
        }
        Handled::Yes
    }

    /// A field key on field B: Backspace deletes the selection, or the letter before the cursor; Delete the selection,
    /// or the letter after it; Left, Right, Home and End move the cursor.
    pub(crate) fn field_key(
        &mut self,
        b2: &saman::Blocking,
        e: &mut Engine,
        b: BlockId,
        k: Named,
    ) -> bool {
        if self.field_state(b).is_none() {
            return k == Named::Backspace && self.view_backspace(b2, e, b);
        }
        match k {
            Named::Left => self.field_move(e, b, Move::Left, false),
            Named::Right => self.field_move(e, b, Move::Right, false),
            Named::Home => self.field_move(e, b, Move::Start, false),
            Named::End => self.field_move(e, b, Move::End, false),
            Named::Backspace => {
                self.field_erase(e, b, Move::Left);
                true
            }
            // at the end, with nothing selected, the key is another's
            Named::Delete => {
                let at_end = self
                    .field_value(e, b)
                    .zip(self.field_cut(e, b))
                    .is_some_and(|(v, c)| c.is_empty() && c.head == v.len());
                if !at_end {
                    self.field_erase(e, b, Move::Right);
                }
                !at_end
            }
            _ => false,
        }
    }
}

/// AT, or the boundary of characters before it: a place that the last frame drew in a text that was written since.
fn boundary(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// Where the caret stands in the composed text TEXT for the input method's CURSOR (byte offsets): none when it hides it,
/// the end of the range, or the end of the text when the range is not between two characters.
fn caret_of(text: &str, cursor: (i32, i32)) -> Option<usize> {
    if cursor == (-1, -1) {
        return None;
    }
    let at = |x: i32| {
        usize::try_from(x)
            .ok()
            .filter(|x| text.is_char_boundary(*x))
    };
    Some(at(cursor.0).and(at(cursor.1)).unwrap_or(text.len()))
}
