//! A piece that a menu is about: the one that was clicked, by its id, whatever is selected ([`crate::menus`]).

use mynd::BlockId;
use skra::pieces::Origin;
use smidja::TabId;
use tafl::AnyObj;

use super::act::Go;
use super::page;
use super::rows::{Kind, RowId};
use super::view::View;
use crate::frame::{App, Changed};

/// What a menu has to know of a piece.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Facts {
    /// It is a piece that the Clipboard keeps, and not a deletion of a file or a text that is not kept.
    pub piece: bool,
    /// It was deleted, and can come back.
    pub gone: bool,
    pub pinned: bool,
    pub text: bool,
    /// It is known where it is from.
    pub place: bool,
    /// The last thing that was done in the text is a paste, which it can take the place of.
    pub replaces: bool,
}

impl App {
    /// The piece that the object IT of window OS shows, and the tab of its view. None while its view asks or edits: only
    /// the answer ends that.
    pub(crate) fn piece_at(&self, os: u64, it: AnyObj) -> Option<(u64, RowId)> {
        let mut open = self.clip.open.iter().filter(|(_, v)| v.os == os);
        let (tab, v, row) = open.find_map(|(tab, v)| Some((*tab, v, v.row_of(it)?)))?;
        (v.asks.is_none() && v.edit.is_none() && v.naming.is_none()).then_some((tab, row))
    }

    /// The selected piece of the Clipboard view that has the keys of window OS in its list, and the block of its row.
    pub(crate) fn piece_with_keys(&self, os: u64) -> Option<(u64, RowId, Option<BlockId>)> {
        let tab = self.clip_at(os)?;
        let v = self.clip.open.get(&tab)?;
        if v.asks.is_some() || v.edit.is_some() || v.naming.is_some() {
            return None;
        }
        let docs = self.docs.docs();
        let row = v.row()?.id;
        let list = docs.tagged(os, &page::list(tab)).first().copied();
        let block = list
            .zip(v.object_of(row))
            .and_then(|(l, o)| docs.item_block(l, o.key()));
        Some((tab, row, block))
    }

    /// The piece ROW of tab TAB, while its view has it.
    pub(crate) fn piece_facts(&mut self, os: u64, tab: u64, row: RowId) -> Option<Facts> {
        let target = self.clip_target(os).map(|t| t.view);
        let replaces = self.last_paste(os).is_some_and(|p| Some(p.view) == target);
        let v = self.clip.open.get(&tab)?;
        let r = v.rows().iter().find(|r| r.id == row)?;
        Some(Facts {
            piece: matches!(r.id, RowId::Piece(_)),
            gone: r.kind == Kind::Gone,
            pinned: r.pinned,
            text: r.has_text(),
            place: r.has_text() && matches!(r.origin, Some(Origin::File { .. })),
            replaces,
        })
    }

    /// The piece ROW of tab TAB is the selected one of its view.
    pub(crate) fn choose_piece(&mut self, tab: u64, row: RowId) {
        if let Some(v) = self.clip.open.get_mut(&tab) {
            v.choose(row);
        }
    }

    /// The command ID on the piece ROW of tab TAB in window OS, whatever is selected there. It is selected then, and the
    /// keys are in its list.
    pub(crate) fn act_on_piece(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        (tab, row): (u64, RowId),
        id: &str,
    ) -> villa::Result<Changed> {
        self.sync_clipboard(b);
        let gone = || villa::Error::not_found("This piece is not in the list any more.");
        let v = self.clip.open.get_mut(&tab).ok_or_else(gone)?;
        if !v.rows().iter().any(|r| r.id == row) {
            return Err(gone());
        }
        v.choose(row);
        let small = v.small.is_some();
        // the marked pieces go in together; one beside them goes in alone
        let v = self.clip.open.get(&tab);
        let marked = v.map(|v| self.marked(v)).unwrap_or_default();
        let beside = !marked.is_empty() && !marked.iter().any(|r| r.id == row);
        if beside {
            self.clear_marks(os);
        }
        if !small {
            self.keys_to_clipboard(os, TabId(tab));
        }
        let done = match id {
            "clipboard.paste" => self.paste_piece(b, os, tab, Go::ToText)?,
            "clipboard.paste-stay" => self.paste_piece(b, os, tab, Go::Stay)?,
            "clipboard.replace" => self.paste_piece(b, os, tab, Go::Replace)?,
            "clipboard.copy" => self.copy_piece(os, tab)?,
            "clipboard.edit" => self.edit_piece(b, os, tab)?,
            "clipboard.show-place" => self.go_to_place(os, tab)?,
            "clipboard.delete-everywhere" => self.delete_everywhere(os, tab)?,
            "clipboard.name" => {
                self.name_piece(b, os, tab);
                self.all_dirty()
            }
            "clipboard.pin" => {
                self.pin_piece(tab);
                self.all_dirty()
            }
            "clipboard.bring-back" => {
                self.bring_back(tab, None);
                self.all_dirty()
            }
            "clipboard.delete" => {
                self.delete_piece(os, tab, false);
                self.all_dirty()
            }
            _ => return Err(villa::Error::unavailable("The editor cannot do this yet.")),
        };
        self.keys_to_small(os);
        Ok(done)
    }
}

impl View {
    /// The object of the row ID.
    fn object_of(&self, id: RowId) -> Option<tafl::Obj<super::PieceRow>> {
        let at = self.rows().iter().position(|r| r.id == id)?;
        self.object_at(at)
    }
}
