//! Fields: a field writes its state cell directly on a commit; the IME's preedit is display-only (underlined) until it
//! is committed. Positions are chars, as `skel::ime::Surrounding` counts them; the cursor is at the field's end. A
//! focused view takes the same events through the one writer (`crate::view`'s IME).

use glitnir::geom::Rect;
use lykill::Named;
use tafl::{Engine, Origin, State};

use crate::block::{BlockId, Kind};
use crate::host::Documents;
use crate::input::{Handled, TextEv};

impl Documents {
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
        let Some(state) = self.field_state(b) else {
            return self.view_text_input(b2, e, b, ev);
        };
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
                let mut s = e.peek(state);
                s.push_str(&t);
                e.write(Origin::User, |w| state.set(w, s));
            }
            TextEv::DeleteSurrounding { before, .. } => {
                // the cursor is at the field's end: nothing lies after it, so there is nothing to delete for AFTER
                let s = e.peek(state);
                let keep = s.chars().count().saturating_sub(before);
                let s: String = s.chars().take(keep).collect();
                e.write(Origin::User, |w| state.set(w, s));
            }
        }
        Handled::Yes
    }

    /// A field key on field B: Backspace deletes the char before the cursor.
    pub(crate) fn field_key(
        &mut self,
        b2: &saman::Blocking,
        e: &mut Engine,
        b: BlockId,
        k: Named,
    ) -> bool {
        if k != Named::Backspace {
            return false;
        }
        let Some(state) = self.field_state(b) else {
            return self.view_backspace(b2, e, b);
        };
        let mut s = e.peek(state);
        s.pop();
        e.write(Origin::User, |w| state.set(w, s));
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
