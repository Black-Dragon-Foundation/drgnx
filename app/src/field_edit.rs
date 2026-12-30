//! The edit commands in the one-line fields (the palette's, a view's filter, a name): the one place that takes them for
//! every field (docs/develop/clipboard.md, "A one-line field"). A field's selection and undo steps are `mynd`'s; a paste
//! reads the clipboard as a paste into a file does ([`crate::paste`]).

use lykill::{KeyContext, KeyEvent, Resolution, Session};
use mynd::BlockId;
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
    /// The selection, or with none the word before the cursor.
    DeleteWord,
    /// The selection: nothing lies after the cursor.
    Delete,
    Undo,
}

fn does(id: &str) -> Option<Does> {
    Some(match id {
        "select.all" => Does::SelectAll,
        "edit.copy" => Does::Copy,
        "edit.cut" => Does::Cut,
        "edit.paste" | "edit.paste-indented" => Does::Paste,
        "edit.delete-word-backward" | "edit.kill-word-backward" => Does::DeleteWord,
        "edit.delete-forward"
        | "edit.delete-word-forward"
        | "edit.kill-word-forward"
        | "edit.kill-to-line-end" => Does::Delete,
        "edit.undo" => Does::Undo,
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
            Does::SelectAll | Does::DeleteWord | Does::Paste => true,
            Does::Copy | Does::Cut | Does::Delete => docs.field_selected(&self.engine, field),
            Does::Undo => docs.field_can_undo(&self.engine, field),
        };
        takes.then_some(field)
    }

    /// The key EV of window OS in a field, when it is one of a file's edit keys that the field takes. A view that binds
    /// the key to a command of its own keeps it for an undo (the History's `ctrl+z` goes to an older change).
    pub(crate) fn field_edit_key(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        ev: KeyEvent,
    ) -> Option<Changed> {
        self.keys_field(os)?;
        let cx = field_keys_context(KeyContext::new());
        let at = Session::new(crate::keys::CHORD_WAIT).feed(&self.keymap, ev, &cx);
        let Resolution::Command(id) = at else {
            return None;
        };
        self.field_for(os, &id)?;
        if does(&id) == Some(Does::Undo) {
            let views = self.key_context(os);
            let at = Session::new(crate::keys::CHORD_WAIT).feed(&self.keymap, ev, &views);
            if matches!(at, Resolution::Command(own) if does(&own).is_none()) {
                return None;
            }
        }
        Some(self.run_id(b, os, &id, Value::Null))
    }

    /// Run the command ID in FIELD of window OS ([`App::field_for`]).
    pub(crate) fn field_command(&mut self, os: u64, field: BlockId, id: &str) -> Changed {
        let Some(does) = does(id) else {
            return Changed::Nothing;
        };
        match does {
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
            Does::DeleteWord => self.change_field(os, |docs, e| docs.field_remove_word(e, field)),
            Does::Delete => self.change_field(os, |docs, e| {
                docs.field_remove_selection(e, field);
            }),
            Does::Undo => self.change_field(os, |docs, e| {
                docs.field_undo(e, field);
            }),
        }
    }

    /// The value of FIELD goes to the clipboard of window OS, and to the pieces unless the field is private.
    fn copy_field(&mut self, os: u64, field: BlockId, how: How) -> Changed {
        match self.docs.docs().field_value(&self.engine, field) {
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
        let (typed_before, palette_before) = (self.explorer_query(), self.palette_query());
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
