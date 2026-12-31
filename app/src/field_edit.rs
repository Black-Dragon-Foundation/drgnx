//! The edit commands in the one-line fields (the palette's, a view's filter, a name): the one place that takes them for
//! every field (docs/develop/clipboard.md, "A one-line field"). A field's selection and undo steps are `mynd`'s; a paste
//! reads the clipboard as a paste into a file does ([`crate::paste`]).

use lykill::{KeyContext, KeyEvent, Resolution, Session};
use mynd::{BlockId, Case, Move, Tweak};
use serde_json::Value;
use skra::pieces::How;

use crate::frame::{App, Changed};
use crate::paste::AskField;

/// The most characters that a paste gives a field.
pub(crate) const FIELD_MAX: usize = 4096;

/// What a command does in a field, when the field has something for it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Does {
    SelectAll,
    Copy,
    Cut,
    Paste,
    /// The cursor goes there; `true` keeps the other end of the selection.
    Move(Move, bool),
    /// The selection, or with none what lies between the cursor and where the move would take it.
    Delete(Move),
    Tweak(Tweak),
    /// Wait for the letter that says how far a cut goes.
    Zap,
    Undo,
    Redo,
}

/// Where a move command takes the cursor of a field: the name after `cursor.` or `select.`.
fn target(name: &str) -> Option<Move> {
    Some(match name {
        "left" => Move::Left,
        "right" => Move::Right,
        "word-left" => Move::WordLeft,
        "word-right" => Move::WordRight,
        "line-start" | "line-text" | "line-home" | "doc-start" => Move::Start,
        "line-end" | "doc-end" => Move::End,
        _ => return None,
    })
}

fn does(id: &str) -> Option<Does> {
    if let Some(to) = id.strip_prefix("cursor.").and_then(target) {
        return Some(Does::Move(to, false));
    }
    if let Some(to) = id.strip_prefix("select.").and_then(target) {
        return Some(Does::Move(to, true));
    }
    Some(match id {
        "select.all" => Does::SelectAll,
        "edit.copy" => Does::Copy,
        "edit.cut" => Does::Cut,
        "edit.paste" | "edit.paste-indented" => Does::Paste,
        "edit.delete-word-backward" | "edit.kill-word-backward" => Does::Delete(Move::WordLeft),
        "edit.delete-backward" => Does::Delete(Move::Left),
        "edit.delete-forward" => Does::Delete(Move::Right),
        "edit.delete-word-forward" | "edit.kill-word-forward" => Does::Delete(Move::WordRight),
        "edit.kill-to-line-end" => Does::Delete(Move::End),
        "edit.swap-letters" => Does::Tweak(Tweak::SwapLetters),
        "edit.swap-words" => Does::Tweak(Tweak::SwapWords),
        "cursor.swap-mark" => Does::Tweak(Tweak::SwapEnds),
        "edit.upper" => Does::Tweak(Tweak::Case(Case::Upper)),
        "edit.lower" => Does::Tweak(Tweak::Case(Case::Lower)),
        "edit.capital" => Does::Tweak(Tweak::Case(Case::Capital)),
        "edit.kill-to-letter" => Does::Zap,
        "edit.undo" => Does::Undo,
        "edit.redo" => Does::Redo,
        _ => return None,
    })
}

/// The conditions under which a file has its keys: a field takes the same ones.
pub(crate) fn field_keys_context(cx: KeyContext) -> KeyContext {
    cx.with_flag("fileView", true).with_flag("fileText", true)
}

/// TEXT as the one line that a field takes, and whether it was cut at MOST characters. The line ends at its end go; a
/// line end inside it and a tab are one blank, and no other control character goes in.
pub(crate) fn one_line(text: &str, most: usize) -> (String, bool) {
    let mut chars = text.trim_end_matches(['\r', '\n']).chars().peekable();
    let mut line = String::new();
    let mut n = 0;
    while let Some(c) = chars.next() {
        let c = match c {
            '\r' if chars.peek() == Some(&'\n') => continue,
            '\r' | '\n' | '\t' | '\u{2028}' | '\u{2029}' => ' ',
            c if c.is_control() => continue,
            c => c,
        };
        if n == most {
            return (line, true);
        }
        line.push(c);
        n += 1;
    }
    (line, false)
}

impl App {
    /// The field that gets what is typed in window OS; none when a view or a menu has the keys.
    pub(crate) fn keys_field(&self, os: u64) -> Option<BlockId> {
        let docs = self.docs.docs();
        if self.menu_over(os) || docs.keys_view(os).is_some() {
            return None;
        }
        docs.input_field(os)
    }

    /// The field of window OS that takes the command ID now. A list that gives its letters to a field gives it a paste
    /// too; everything else is the field's only while the field itself has the keys, and only when it has something for
    /// it: a copy with no selection is for what else has that key.
    pub(crate) fn field_for(&mut self, os: u64, id: &str) -> Option<BlockId> {
        let does = does(id)?;
        let field = self.keys_field(os)?;
        if does == Does::Paste {
            return Some(field);
        }
        let docs = self.docs.docs();
        if !docs.text_focused(os) {
            return None;
        }
        let takes = match does {
            Does::SelectAll | Does::Tweak(_) | Does::Zap | Does::Paste => true,
            // an empty field has nowhere to go and nothing to delete: the arrows and Backspace are then for the list
            // that the field stands over (the card's groups and its sign)
            Does::Move(..) | Does::Delete(_) => docs
                .field_value(&self.engine, field)
                .is_some_and(|text| !text.is_empty()),
            Does::Copy | Does::Cut => docs.field_selected(&self.engine, field),
            Does::Undo => docs.field_can_undo(&self.engine, field),
            Does::Redo => docs.field_can_redo(&self.engine, field),
        };
        takes.then_some(field)
    }

    /// The key EV of window OS in a field, when it is one of a file's edit keys that the field takes. A field that has the
    /// keys and a step to take back takes the undo also from a view that binds the key (the History's `ctrl+z`).
    pub(crate) fn field_edit_key(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        ev: KeyEvent,
    ) -> Option<Changed> {
        self.keys_field(os)?;
        let cx = field_keys_context(KeyContext::new());
        let at = Session::new(self.fixed.chord_wait).feed(&self.keymap, ev, &cx);
        let Resolution::Command(id) = at else {
            return None;
        };
        self.field_for(os, &id)?;
        Some(self.run_id(b, os, &id, Value::Null))
    }

    /// Run the command ID in FIELD of window OS ([`App::field_for`]).
    pub(crate) fn field_command(&mut self, os: u64, field: BlockId, id: &str) -> Changed {
        let Some(does) = does(id) else {
            return Changed::Nothing;
        };
        self.zap_field = None;
        match does {
            Does::Zap => {
                self.zap_field = Some(field);
                let words = "Type the letter to delete up to";
                self.said.insert(os, words.to_owned());
                self.sync_chrome();
                self.dirty(os)
            }
            // the turn asks the desktop for the text ([`App::turn`])
            Does::Paste => {
                self.field_paste = Some(AskField { os, field });
                self.all_dirty()
            }
            Does::SelectAll => {
                self.docs.documents().field_select_all(&self.engine, field);
                self.all_dirty()
            }
            Does::Copy => self.copy_field(os, field, How::Copied),
            Does::Cut => {
                let out = self.copy_field(os, field, How::Cut);
                self.change_field(os, |docs, e| {
                    docs.field_remove_selection(e, field);
                });
                out
            }
            Does::Move(to, extend) => {
                self.docs
                    .documents()
                    .field_move(&self.engine, field, to, extend);
                self.all_dirty()
            }
            Does::Delete(to) => self.change_field(os, |docs, e| docs.field_erase(e, field, to)),
            Does::Tweak(how) => self.change_field(os, |docs, e| docs.field_tweak(e, field, how)),
            Does::Undo => self.change_field(os, |docs, e| {
                docs.field_undo(e, field);
            }),
            Does::Redo => self.change_field(os, |docs, e| {
                docs.field_redo(e, field);
            }),
        }
    }

    /// What is selected in FIELD goes to the clipboard of window OS, and to the pieces unless the field is private.
    fn copy_field(&mut self, os: u64, field: BlockId, how: How) -> Changed {
        match self.docs.docs().field_selection(&self.engine, field) {
            Some(text) => {
                let private = self.private_field(os);
                self.copied_field(os, how, text, private)
            }
            None => Changed::Nothing,
        }
    }

    /// Whether the field that has the keys of window OS holds a text that must not be kept: the text that the user
    /// deletes everywhere.
    pub(crate) fn private_field(&mut self, os: u64) -> bool {
        self.palette.at.is_none() && self.forget_at(os).is_some()
    }

    /// WRITE changes the value of the field of window OS: what follows a field's text follows it, as after a typed key.
    pub(crate) fn change_field(
        &mut self,
        os: u64,
        write: impl FnOnce(&mut mynd::Documents, &mut tafl::Engine),
    ) -> Changed {
        let (typed_before, palette_before) = (self.explorer_query(os), self.palette_query());
        self.quick.enter = false;
        write(self.docs.documents(), &mut self.engine);
        self.explorer_filtered(os, &typed_before);
        self.palette_typed(&palette_before);
        self.all_dirty()
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: example
    use super::one_line;

    #[test]
    fn a_text_of_several_lines_is_one_line_with_no_control_characters() {
        let text = "one\r\ntwo\nthree\rfour\tfive\u{1b}[0m\u{7}\n\n";
        assert_eq!(one_line(text, 100).0, "one two three four five[0m");
        assert_eq!(one_line("abcdef", 4), ("abcd".to_owned(), true));
        assert_eq!(one_line("abcd\n", 4), ("abcd".to_owned(), false));
    }
}
