//! What the user makes of a piece in the Clipboard: a pin, a name, another text. A deletion that gets a pin or a name is a
//! piece from then on. An edited text is a new piece, and the old one stays.

use std::sync::Arc;

use mynd::Taken;
use skra::pieces::{How, Origin, PieceId};
use smidja::TabId;

use super::act::taken_of;
use super::owner::{Act, Private};
use super::page;
use super::rows::{Row, RowId};
use super::view::{Asks, TEXT_HERE, View, is_small};
use crate::frame::{App, Changed};

/// The text of a piece that the user edits.
pub(super) struct Edit {
    /// The row as it is in the list.
    pub row: Row,
    /// The text as it is now, and the version of its document that it is from.
    pub text: Arc<str>,
    version: Option<u64>,
    /// The text showed in the place of the list before.
    was_open: bool,
}

impl Edit {
    fn changed(&self) -> bool {
        !self.text.is_empty() && *self.text != *self.row.text
    }
}

impl App {
    /// The piece that the selected row of tab TAB is. A deletion becomes one, which is selected then; when it cannot, the
    /// view says why.
    fn piece_of(&mut self, tab: u64) -> Option<PieceId> {
        let row = self.clip.open.get(&tab)?.row()?.clone();
        let id = match row.id {
            RowId::Piece(id) => return row.has_text().then_some(id),
            RowId::NotKept => return None,
            RowId::Deletion(..) => {
                let origin = row.origin.clone()?;
                let private = self.private_of(&origin);
                match self.kept_text(How::Killed, origin, &taken_of(&row), private) {
                    Ok(id) => id,
                    Err(why) => {
                        self.tell(tab, why.to_owned());
                        return None;
                    }
                }
            }
        };
        self.clip.open.get_mut(&tab)?.choose(RowId::Piece(id));
        Some(id)
    }

    /// The piece that has the text of TAKEN: the one that is there, or a new one from ORIGIN. PRIVATE says if the disk may
    /// have it; when that is not known the hub is asked. The error says why there is none.
    fn kept_text(
        &mut self,
        how: How,
        origin: Origin,
        taken: &Taken,
        private: Option<Private>,
    ) -> Result<PieceId, &'static str> {
        let rows = self.pieces.rows();
        if let Some(same) = rows.iter().find(|p| *p.text == *taken.text) {
            return Ok(same.id);
        }
        if let Some(id) = self.keep_piece(how, origin, taken, private) {
            return Ok(id);
        }
        let bytes = taken.text.as_bytes();
        Err(
            if private == Some(Private::Denied) || stig::secret::content(bytes) {
                "Secret text is not kept."
            } else if self.pieces.paused() {
                "Nothing new is kept now."
            } else {
                "This text is too large to keep."
            },
        )
    }

    /// The selected piece of tab TAB gets a pin, or loses the one that it has.
    pub(super) fn pin_piece(&mut self, tab: u64) {
        let row = self.clip.open.get(&tab).and_then(View::row);
        let on = !row.is_some_and(|r| r.pinned);
        let Some(id) = self.piece_of(tab) else {
            return;
        };
        self.pieces.take(Act::Pin { id, on });
        if let Some(v) = self.clip.open.get_mut(&tab) {
            v.say(if on { "Pinned." } else { "Not pinned." }.to_owned());
        }
    }

    /// The field for the name of the selected piece of tab TAB shows, and has the keys of window OS.
    pub(super) fn name_piece(&mut self, b: &saman::Blocking, os: u64, tab: u64) {
        let Some(v) = self.clip.open.get_mut(&tab) else {
            return;
        };
        let Some(row) = v.row().filter(|r| r.has_text()).cloned() else {
            return;
        };
        (v.naming, v.asks) = (Some(row.id), None);
        let (field, name) = (v.core.name, row.name.unwrap_or_default());
        self.engine
            .write(tafl::Origin::User, |w| field.set(w, name));
        // the field is there from now, not from the next frame: the next key is for it
        self.sync_clipboard(b);
        let docs = self.docs.documents();
        docs.sync(&mut self.engine);
        let group = page::name(tab);
        if !docs.focus_field_now(os, &group) {
            docs.focus_field(os, &group);
        }
    }

    /// The selected piece of tab TAB gets the name that the field has. An empty one takes its name away.
    pub(super) fn name_it(&mut self, os: u64, tab: u64) {
        let Some(v) = self.clip.open.get_mut(&tab) else {
            return;
        };
        if v.naming.take().is_none() {
            return;
        }
        let field = v.core.name;
        let piece = matches!(v.picked, Some(RowId::Piece(_)));
        let name = self.engine.peek(field).trim().to_owned();
        self.docs.documents().want_list(os, &page::tag(tab));
        if name.is_empty() && !piece {
            return;
        }
        let Some(id) = self.piece_of(tab) else {
            return;
        };
        let says = if name.is_empty() {
            "It has no name.".to_owned()
        } else {
            format!("Pinned, {name}.")
        };
        self.pieces.take(Act::Name { id, name });
        if let Some(v) = self.clip.open.get_mut(&tab) {
            v.say(says);
        }
    }

    /// The text of the selected piece of tab TAB is an editor, which has the keys of window OS. From the small list the
    /// whole Clipboard opens first.
    pub(super) fn edit_piece(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        tab: u64,
    ) -> villa::Result<Changed> {
        let v = self.clip.open.get(&tab).filter(|v| v.edit.is_none());
        let row = v.and_then(View::row).filter(|r| r.has_text());
        let Some(row) = row.cloned() else {
            return Ok(Changed::Nothing);
        };
        if row.text.len() > TEXT_HERE {
            self.tell(tab, "This text is too large to edit here.".to_owned());
            return Ok(self.all_dirty());
        }
        let tab = if is_small(tab) {
            self.whole_view(b, os)?;
            self.current_tab(os).map_or(tab, |TabId(tab)| tab)
        } else {
            tab
        };
        if let Some(mut v) = self.clip.open.remove(&tab) {
            self.start_edit(&mut v, row);
            self.clip.open.insert(tab, v);
        }
        Ok(self.all_dirty())
    }

    fn start_edit(&mut self, v: &mut View, row: Row) {
        self.close_piece(v);
        (v.naming, v.asks) = (None, None);
        v.marked.clear();
        v.shown = Some((row.id, Arc::clone(&row.text)));
        self.show_editor(v, &row);
        if v.doc.is_none() {
            // there is no view for it: the text is read again at the next sync
            v.shown = None;
            return;
        }
        v.edit = Some(Edit {
            text: Arc::clone(&row.text),
            row,
            version: None,
            was_open: std::mem::replace(&mut v.text_open, true),
        });
        self.docs.documents().focus_view(v.os, v.core.text.clone());
    }

    /// The edit of the view V has the text of its document as it is now; whether that is another one.
    pub(super) fn read_edit(&self, v: &mut View) -> bool {
        let (Some(doc), Some(edit)) = (v.doc, &mut v.edit) else {
            return false;
        };
        let read = self.docs.docs().text_doc(doc, |d| {
            let text = d.buffer();
            let version = text.local_version();
            (edit.version != Some(version)).then(|| (version, text.slice(0..text.len_chars())))
        });
        let Ok(Some((version, text))) = read else {
            return false;
        };
        edit.version = Some(version);
        let other = *edit.text != *text;
        if other {
            edit.text = text.into();
        }
        other
    }

    /// The edit in the view V ends. With KEEP its text is a new piece, when it is another one: that piece.
    pub(super) fn end_edit(&mut self, v: &mut View, keep: bool) -> Option<PieceId> {
        self.read_edit(v);
        let edit = v.edit.take()?;
        v.text_open = edit.was_open;
        self.close_piece(v);
        if !keep {
            return None;
        }
        match self.keep_edit(&edit) {
            Ok(piece) => piece,
            Err(why) => {
                v.line = why.to_owned();
                v.say(why.to_owned());
                None
            }
        }
    }

    /// [`App::end_edit`] for the view of tab TAB.
    pub(super) fn end_edit_of(&mut self, tab: u64, keep: bool) -> Option<PieceId> {
        let mut v = self.clip.open.remove(&tab)?;
        let piece = self.end_edit(&mut v, keep);
        self.clip.open.insert(tab, v);
        piece
    }

    /// The user goes out of the edit in tab TAB of window OS. New words go only after a question.
    pub(super) fn leave_edit(&mut self, os: u64, tab: u64) {
        let Some(mut v) = self.clip.open.remove(&tab) else {
            return;
        };
        self.read_edit(&mut v);
        let other = v.edit.as_ref().is_some_and(|e| *e.text != *e.row.text);
        if other {
            v.asks = Some(Asks::Edit);
        }
        self.clip.open.insert(tab, v);
        if other {
            // the answer that changes nothing takes the keyboard
            self.docs.documents().clear_focus(os);
        } else {
            self.drop_edit(os, tab);
        }
    }

    /// The edit in tab TAB ends, and its text goes.
    pub(super) fn drop_edit(&mut self, os: u64, tab: u64) {
        if let Some(v) = self.clip.open.get_mut(&tab) {
            v.asks = None;
        }
        self.end_edit_of(tab, false);
        self.docs.documents().want_list(os, &page::tag(tab));
    }

    /// The question in tab TAB is answered with no: nothing changed, and the keys are where they were.
    pub(super) fn answer_no(&mut self, os: u64, tab: u64) {
        let Some(v) = self.clip.open.get_mut(&tab) else {
            return;
        };
        v.asks = None;
        let docs = self.docs.documents();
        if v.edit.is_some() {
            docs.focus_view(os, v.core.text.clone());
        } else {
            docs.want_list(os, &page::tag(tab));
        }
    }

    /// The text of EDIT is a new piece, when the user changed it. The error says why it cannot be one.
    pub(super) fn keep_edit(&mut self, edit: &Edit) -> Result<Option<PieceId>, &'static str> {
        let from = self.origin_of_edit(&edit.row);
        let Some((origin, private)) = from.filter(|_| edit.changed()) else {
            return Ok(None);
        };
        let taken = Taken::of(vec![edit.text.to_string()], 0);
        self.kept_text(How::Edited, origin, &taken, private)
            .map(Some)
    }

    /// Where a text that was made of ROW is from, and if the disk may have it: what the piece itself may.
    pub(super) fn origin_of_edit(&self, row: &Row) -> Option<(Origin, Option<Private>)> {
        match row.id {
            RowId::Piece(from) => {
                let private = if row.memory.is_none() {
                    Private::Normal
                } else {
                    Private::Ignored
                };
                Some((Origin::Edited { from }, Some(private)))
            }
            _ => {
                let origin = row.origin.clone()?;
                let private = self.private_of(&origin);
                Some((origin, private))
            }
        }
    }

    /// Whether the keys of window OS are in the text of a piece that is edited, or in the field of a name: they are the keys
    /// of a text there, and not those of the list.
    pub(crate) fn edits_piece(&self, os: u64) -> bool {
        let docs = self.docs.docs();
        if let Some(view) = docs.keys_view(os) {
            let mut open = self.clip.open.values();
            return open.any(|v| v.edit.is_some() && v.core.text.get() == Some(view));
        }
        self.names_piece(os)
    }

    /// Whether the keys of window OS are in the field of a name.
    pub(super) fn names_piece(&self, os: u64) -> bool {
        let docs = self.docs.docs();
        let at = docs.focused(os).and_then(|b| docs.tag(b));
        let mut open = self.clip.open.iter();
        open.any(|(tab, v)| {
            v.os == os && v.naming.is_some() && at.is_some_and(|t| *t == page::name(*tab))
        })
    }
}
