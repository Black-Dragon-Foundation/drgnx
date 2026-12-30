//! Fields: a field writes its state cell directly on a commit; the IME's preedit is display-only (underlined) until it
//! is committed. Positions are chars, as `skel::ime::Surrounding` counts them; the cursor is at the field's end. A
//! focused view takes the same events through the one writer (`crate::view`'s IME).
//!
//! A field has one selection, the whole value (`field_select_all`), and its own undo steps. [`FieldEdits`] is both. They
//! are keyed by the value: a value that the program wrote since is another one, so the selection and the steps are
//! gone with it and can never be stale.

use glitnir::geom::Rect;
use lykill::Named;
use tafl::{Engine, Origin, State};

use crate::block::{BlockId, Kind};
use crate::host::Documents;
use crate::input::{Handled, TextEv};

/// The most undo steps a field keeps.
const STEPS: usize = 100;

/// How a field's value changed: a run of one kind is one step.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Step {
    Typed,
    Erased,
    Other,
}

/// A field's selection and its undo steps.
#[derive(Debug, Default)]
pub(crate) struct FieldEdits {
    /// The value that was selected as a whole.
    selected: Option<String>,
    /// Each step: the value before, the value after, its kind.
    steps: Vec<(String, String, Step)>,
}

impl FieldEdits {
    /// Whether the whole of VALUE is selected.
    pub(crate) fn selects(&self, value: &str) -> bool {
        !value.is_empty() && self.selected.as_deref() == Some(value)
    }

    /// The value went from BEFORE to AFTER.
    fn note(&mut self, before: String, after: &str, kind: Step) {
        self.selected = None;
        match self.steps.last_mut() {
            Some((_, last, was)) if *last == before && *was == kind && kind != Step::Other => {
                after.clone_into(last);
            }
            Some((_, last, _)) if *last != before => {
                // the program wrote the value since: the older steps are of another text
                self.steps = vec![(before, after.to_owned(), kind)];
            }
            _ => self.steps.push((before, after.to_owned(), kind)),
        }
        if self.steps.len() > STEPS {
            self.steps.remove(0);
        }
    }
}

/// VALUE with its last word, and the blanks after it, taken off: a word is a run of letters and digits, or a run of other
/// signs.
fn without_word(value: &str) -> &str {
    let t = value.trim_end();
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let Some(last) = t.chars().next_back().map(word) else {
        return t;
    };
    t.trim_end_matches(|c: char| !c.is_whitespace() && word(c) == last)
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

    /// Whether the whole value of field B is selected.
    pub fn field_selected(&self, e: &Engine, b: BlockId) -> bool {
        let value = self.field_value(e, b);
        value.is_some_and(|v| self.inp.edits.get(&b).is_some_and(|x| x.selects(&v)))
    }

    /// Select the whole value of field B; false when it has none.
    pub fn field_select_all(&mut self, e: &Engine, b: BlockId) -> bool {
        let Some(value) = self.field_value(e, b).filter(|v| !v.is_empty()) else {
            return false;
        };
        self.inp.edits.entry(b).or_default().selected = Some(value);
        true
    }

    /// End the selection of field B.
    pub fn field_unselect(&mut self, b: BlockId) {
        if let Some(x) = self.inp.edits.get_mut(&b) {
            x.selected = None;
        }
    }

    /// TEXT goes into field B at the cursor, or in place of the selection, as one step.
    pub fn field_insert(&mut self, e: &mut Engine, b: BlockId, text: &str) {
        self.field_put(e, b, text, Step::Other);
    }

    /// Delete the selection of field B; false when it has none.
    pub fn field_remove_selection(&mut self, e: &mut Engine, b: BlockId) -> bool {
        if !self.field_selected(e, b) {
            return false;
        }
        self.field_write(e, b, String::new(), Step::Other);
        true
    }

    /// Delete the selection of field B, or with none the word before the cursor.
    pub fn field_remove_word(&mut self, e: &mut Engine, b: BlockId) {
        if self.field_remove_selection(e, b) {
            return;
        }
        if let Some(value) = self.field_value(e, b) {
            self.field_write(e, b, without_word(&value).to_owned(), Step::Other);
        }
    }

    /// Whether field B has a step to take back.
    pub fn field_can_undo(&self, e: &Engine, b: BlockId) -> bool {
        let value = self.field_value(e, b);
        let last = self.inp.edits.get(&b).and_then(|x| x.steps.last());
        value
            .zip(last)
            .is_some_and(|(v, (_, after, _))| v == *after)
    }

    /// Take the last step of field B back; false when it has none.
    pub fn field_undo(&mut self, e: &mut Engine, b: BlockId) -> bool {
        if !self.field_can_undo(e, b) {
            return false;
        }
        let Some(state) = self.field_state(b) else {
            return false;
        };
        let Some(x) = self.inp.edits.get_mut(&b) else {
            return false;
        };
        let Some((before, _, _)) = x.steps.pop() else {
            return false;
        };
        x.selected = None;
        e.write(Origin::User, |w| state.set(w, before));
        true
    }

    fn field_put(&mut self, e: &mut Engine, b: BlockId, text: &str, kind: Step) {
        let Some(mut value) = self.field_value(e, b) else {
            return;
        };
        let kind = if self.field_selected(e, b) {
            value.clear();
            Step::Other
        } else {
            kind
        };
        value.push_str(text);
        self.field_write(e, b, value, kind);
    }

    /// The one writer of a field's value for what the user does.
    fn field_write(&mut self, e: &mut Engine, b: BlockId, value: String, kind: Step) {
        let Some(state) = self.field_state(b) else {
            return;
        };
        let before = e.peek(state);
        if before == value {
            return;
        }
        self.inp
            .edits
            .entry(b)
            .or_default()
            .note(before, &value, kind);
        e.write(Origin::User, |w| state.set(w, value));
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
                self.field_put(e, b, &t, Step::Typed);
            }
            TextEv::DeleteSurrounding { before, .. } => {
                // the cursor is at the field's end: nothing lies after it, so there is nothing to delete for AFTER
                let Some(s) = self.field_value(e, b) else {
                    return Handled::Yes;
                };
                let keep = s.chars().count().saturating_sub(before);
                let s: String = s.chars().take(keep).collect();
                self.field_write(e, b, s, Step::Erased);
            }
        }
        Handled::Yes
    }

    /// A field key on field B: Backspace deletes the selection, or the char before the cursor; Delete the selection.
    pub(crate) fn field_key(
        &mut self,
        b2: &saman::Blocking,
        e: &mut Engine,
        b: BlockId,
        k: Named,
    ) -> bool {
        if k == Named::Delete && self.field_state(b).is_some() {
            return self.field_remove_selection(e, b);
        }
        if k != Named::Backspace {
            return false;
        }
        if self.field_state(b).is_none() {
            return self.view_backspace(b2, e, b);
        }
        if self.field_remove_selection(e, b) {
            return true;
        }
        if let Some(mut s) = self.field_value(e, b) {
            s.pop();
            self.field_write(e, b, s, Step::Erased);
        }
        true
    }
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
