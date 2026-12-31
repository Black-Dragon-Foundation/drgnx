//! What the user does in a Clipboard view: its commands, its keys, and where the keys go. A press waits in
//! [`super::view::Views`] until the turn has the token for a paste ([`App::run_clipboard`]).

use std::path::PathBuf;
use std::sync::Arc;

use lykill::{KeyCode, KeyEvent, Named};
use mynd::view::ViewModel;
use mynd::{Obj, Taken};
use serde_json::json;
use skra::pieces::Origin;
use smidja::{FocusTarget, How, OpenOpts, Ref, TabId};
use tafl::AnyObj;
use tidindi::{DedupTag, Level, Notice};

use super::copies::hash;
use super::marks::Goes;
use super::owner::{Act, Private};
use super::page;
use super::rows::{Filter, Kind, Row, RowId};
use super::view::{Asks, OUTSIDE, Place, Press, View, is_small, lines_of};
use crate::frame::{App, Changed};
use crate::keys::typed;
use crate::paste::AskPaste;

/// The kind of the page ([`crate::workbench::declarations`]).
pub(crate) const PAGE: &str = "clipboard";

const AGAIN: &str = "The text changed here. Look again.";

/// What follows a paste of a piece: the keys go to the text, or stay in the view; or the piece takes the place of the last
/// paste.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Go {
    ToText,
    Stay,
    Replace,
}

/// Whether the command ID is one of these.
pub(crate) fn is_act(id: &str) -> bool {
    id.starts_with("clipboard.") || id == "history.pause"
}

/// The text of ROW as a copy or a kill has it.
pub(super) fn taken_of(row: &Row) -> Taken {
    let parts = row.part_texts();
    Taken::of(parts.unwrap_or_else(|| vec![row.text.to_string()]), 0)
}

impl App {
    /// The command ID on the object ARG was pressed in window OS: the turn does it.
    pub(crate) fn clip_press(&mut self, os: u64, id: &str, arg: Option<AnyObj>) -> Changed {
        let count = self.presses.get(&os).map_or(1, |p| p.count());
        self.clip.presses.push_back(Press {
            os,
            id: id.to_owned(),
            arg,
            count: if id == "clipboard.choose" { count } else { 1 },
        });
        self.all_dirty()
    }

    /// The presses that wait are done, in order.
    pub(crate) fn run_clipboard(&mut self, b: &saman::Blocking) -> Changed {
        let mut out = Changed::Nothing;
        while let Some(p) = self.clip.presses.pop_front() {
            let done = self.clip_act(b, p.os, &p.id, p.arg, p.count);
            let did = done.unwrap_or_else(|e| self.command_failed_in(p.os, &p.id, &e));
            if did != Changed::Nothing {
                out = did;
            }
        }
        out
    }

    /// The command ID of the Clipboard in window OS.
    pub(crate) fn clip_command(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        id: &str,
    ) -> villa::Result<Changed> {
        self.clip_act(b, os, id, None, 1)
    }

    fn clip_act(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        id: &str,
        arg: Option<AnyObj>,
        count: u32,
    ) -> villa::Result<Changed> {
        match id {
            "clipboard.open" => return self.open_clipboard(b, os),
            "clipboard.delete-all" => return self.ask_delete_all(b, os),
            "history.pause" => {
                let on = !self.pieces.paused();
                self.pieces.take(Act::Pause(on));
                self.sync_chrome();
                return Ok(self.all_dirty());
            }
            "clipboard.outside-switch" => {
                let on: bool = self.settings().get(OUTSIDE)?;
                return self.change_setting(b, OUTSIDE, json!(!on));
            }
            _ => {}
        }
        if id == "clipboard.paste" && self.waits_for_outside(os) {
            return Ok(self.all_dirty());
        }
        for v in self.clip.open.values_mut().filter(|v| v.os == os) {
            v.opened = false;
        }
        // an act is on what is selected and asked now
        self.sync_clipboard(b);
        let Some(tab) = self.clip_tab(os) else {
            return Err(villa::Error::invalid(
                "The Clipboard is not open in this window.",
            ));
        };
        match id {
            "clipboard.choose" if count == 2 => {
                return self.paste_piece(b, os, tab, Go::ToText);
            }
            "clipboard.choose" => {}
            // the key of an edit saves a name too
            "clipboard.paste" if self.names_piece(os) => self.name_it(os, tab),
            "clipboard.paste" | "clipboard.paste-stay" | "clipboard.replace" => {
                let go = match id {
                    "clipboard.paste" => Go::ToText,
                    "clipboard.replace" => Go::Replace,
                    _ => Go::Stay,
                };
                let waits = self.clip.open.get_mut(&tab).filter(|v| v.waits());
                if let Some(v) = waits.filter(|_| go != Go::Replace) {
                    // the rows of the words that were typed before the key are on their way
                    v.enter = Some(go == Go::Stay);
                    return Ok(Changed::Nothing);
                }
                return self.paste_piece(b, os, tab, go);
            }
            "clipboard.copy" => {
                self.copy_piece(os, tab)?;
            }
            "clipboard.bring-back" => self.bring_back(tab, arg),
            "clipboard.mark" => {
                let v = self.clip.open.get(&tab);
                let row = match arg {
                    Some(it) => v.and_then(|v| v.row_of(it)),
                    None => v.and_then(View::row).map(|r| r.id),
                };
                if let Some(row) = row {
                    self.mark_piece(tab, row);
                }
            }
            "clipboard.pin" => self.pin_piece(tab),
            "clipboard.name" => self.name_piece(b, os, tab),
            "clipboard.name-yes" => self.name_it(os, tab),
            "clipboard.edit" => return self.edit_piece(b, os, tab),
            "clipboard.show-place" => return self.go_to_place(os, tab),
            "clipboard.look-in-history" => {
                self.look_in_history(os, tab)?;
                return Ok(self.all_dirty());
            }
            "clipboard.delete-everywhere" => return self.delete_everywhere(os, tab),
            "clipboard.back" => self.step_back(os, tab),
            "clipboard.next" | "clipboard.previous" => {
                let way = if id == "clipboard.next" {
                    Named::Down
                } else {
                    Named::Up
                };
                let ev = KeyEvent::plain(KeyCode::Named(way));
                self.docs.documents().key(b, &mut self.engine, os, ev);
            }
            _ => self.view_act(os, tab, id)?,
        }
        self.keys_to_small(os);
        Ok(self.all_dirty())
    }

    /// The commands that change only what the view of tab TAB shows, and the delete.
    fn view_act(&mut self, os: u64, tab: u64, id: &str) -> villa::Result<()> {
        let Some(v) = self.clip.open.get_mut(&tab) else {
            return Ok(());
        };
        match id {
            "clipboard.filter-all" => v.filter = Filter::All,
            "clipboard.filter-copied" => v.filter = Filter::Copied,
            "clipboard.filter-deleted" => v.filter = Filter::Deleted,
            "clipboard.filter-outside" => v.filter = Filter::Outside,
            "clipboard.filter-pinned" => v.filter = Filter::Pinned,
            "clipboard.indent" => v.indent = !v.indent,
            "clipboard.all-projects" => v.here = false,
            "clipboard.this-project" => v.here = true,
            "clipboard.filters" => v.filters_open = !v.filters_open,
            "clipboard.more" => v.more_open = !v.more_open,
            "clipboard.text-back" => {
                v.text_open = false;
                self.docs.documents().want_list(os, &page::tag(tab));
            }
            "clipboard.delete-yes" if v.asks == Some(Asks::All) => self.delete_all(os, tab),
            "clipboard.delete-yes" if v.asks == Some(Asks::Edit) => self.drop_edit(os, tab),
            "clipboard.delete" | "clipboard.delete-yes" => {
                self.delete_piece(os, tab, id == "clipboard.delete-yes");
            }
            "clipboard.delete-no" => self.answer_no(os, tab),
            _ => return Err(villa::Error::unavailable("The editor cannot do this yet.")),
        }
        Ok(())
    }

    /// The tab of the Clipboard view in window OS: the one with the keys, else the one that is open.
    fn clip_tab(&self, os: u64) -> Option<u64> {
        let mut open = self.clip.open.iter();
        let shows = |(tab, v): &(&u64, &View)| v.os == os && !is_small(**tab);
        self.clip_at(os)
            .or_else(|| open.find(shows).map(|(tab, _)| *tab))
    }

    /// The Clipboard view of window OS shows and has the keys.
    pub(super) fn open_clipboard(
        &mut self,
        b: &saman::Blocking,
        os: u64,
    ) -> villa::Result<Changed> {
        self.close_small(os);
        // a window has one of each page, and no layout is saved: the page needs no key
        let page = Ref::Page {
            page_kind: PAGE.to_owned(),
            key: None,
        };
        self.intent(os, |d, w| {
            let opts = OpenOpts::default();
            d.open(w, page, How::Pin, opts, smidja::Origin::User)
                .map(|_| ())
        })
        .map_err(|r| villa::Error::refused(r.to_string()))?;
        self.copies.opened = true;
        self.sync_clipboard(b);
        let tab = self.current_tab(os);
        self.keys_to(os, tab);
        Ok(self.all_dirty())
    }

    /// Window OS works in tab TAB from now on; the keys stay where they are.
    pub(crate) fn work_in_tab(&mut self, os: u64, tab: TabId) {
        let to = FocusTarget::Tab(tab);
        let done = self.intent(os, |d, w| d.focus(w, to, smidja::Origin::User).map(|_| ()));
        if let Err(r) = done {
            tracing::debug!("a tab was not chosen: {r}");
        }
    }

    /// The keys of window OS go to the Clipboard view of tab TAB: to its list, or to its search when there is no row.
    pub(crate) fn keys_to_clipboard(&mut self, os: u64, tab: TabId) {
        let rows = self.clip.open.get(&tab.0).is_some_and(View::has_rows);
        let docs = self.docs.documents();
        if rows {
            docs.want_list(os, &page::tag(tab.0));
        } else {
            docs.focus_field(os, &page::tag(tab.0));
        }
    }

    /// The keys go back to the text TAB of window OS.
    pub(crate) fn go_back_to(&mut self, os: u64, tab: TabId) {
        self.work_in_tab(os, tab);
        self.keys_to(os, Some(tab));
    }

    /// The selected piece goes in at the cursors of the target, and the keys GO; or the marked ones, or the text that is
    /// edited. One that is deleted comes back, and with no target it is copied. The small list closes.
    pub(super) fn paste_piece(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        tab: u64,
        go: Go,
    ) -> villa::Result<Changed> {
        // a question waits: only its buttons answer it
        let Some(_) = self.clip.open.get(&tab).filter(|v| v.asks.is_none()) else {
            return Ok(Changed::Nothing);
        };
        if self.look_in_history(os, tab)? {
            return Ok(self.all_dirty());
        }
        let Some(v) = self.clip.open.get(&tab) else {
            return Ok(Changed::Nothing);
        };
        let (small, indent, edits) = (v.small, v.indent, v.edit.is_some());
        let own = edits || !self.marked(v).is_empty();
        if !own && v.row().is_some_and(|r| r.kind == Kind::Gone) {
            self.bring_back(tab, None);
            return Ok(self.all_dirty());
        }
        let target = self.clip_target(os);
        let v = self.clip.open.get(&tab);
        let Some(goes) = v.and_then(|v| self.goes(v, target.as_ref().map(|t| t.view))) else {
            return Ok(Changed::Nothing);
        };
        if small.is_some_and(|s| s.field) {
            let done = self.paste_in_field(b, os, &goes.row)?;
            self.mark_pasted(os, goes.id);
            return Ok(done);
        }
        let Some(target) = target else {
            let done = self.copy_goes(os, tab);
            if small.is_some() {
                self.close_small(os);
            }
            return done;
        };
        if let Some(why) = target.off {
            self.tell(tab, why);
            return Ok(self.all_dirty());
        }
        let last = self.last_paste(os).is_some_and(|p| p.view == target.view);
        if go == Go::Replace && !last {
            return Ok(Changed::Nothing);
        }
        // the user sees the text that the piece goes into
        self.end_compare(target.tab);
        if goes.row.has_text() && self.docs.documents().preview_touched(target.view) {
            if let Some(v) = self.clip.open.get_mut(&tab) {
                v.preview_again();
            }
            self.tell(tab, AGAIN.to_owned());
            return Ok(self.all_dirty());
        }
        if small.is_some() {
            self.close_small(os);
        } else {
            self.end_preview_of(tab);
        }
        if go == Go::Replace && !self.take_back(b, target.view)? {
            return Ok(self.edited(os, target.view));
        }
        if !goes.row.has_text() {
            // the row is what the clipboard has, and the turn asks the desktop for it, as for any paste
            self.end_kill();
            self.paste = Some(AskPaste {
                os,
                view: target.view,
                fit: indent,
            });
        } else if self.put_piece(b, os, target.view, &goes, indent)? {
            if small.is_some() {
                self.mark_pasted(os, goes.id);
            } else if goes.marks > 0 {
                self.clear_marks(os);
            }
            if small.is_some_and(|s| s.yank) {
                self.copies.chosen = Some(Arc::new(taken_of(&goes.row)));
            }
            let made = edits.then(|| self.end_edit_of(tab, true)).flatten();
            if let Some(v) = self.clip.open.get_mut(&tab) {
                if let Some(id) = made {
                    // the next look at the list begins at the text that went in
                    v.choose(RowId::Piece(id));
                }
                let what = match goes.marks {
                    0 | 1 => lines_of(&goes.row),
                    n => format!("{n} pieces"),
                };
                v.say(format!("Pasted {what} into {}.", target.name));
            }
        }
        // the small list gave the keys back, but perhaps not to the target
        let there = small.is_some() && self.docs.docs().keys_view(os) == Some(target.view);
        if (go != Go::Stay || small.is_some()) && !there {
            self.go_back_to(os, target.tab);
        }
        Ok(self.all_dirty())
    }

    /// GOES goes in at the cursors of view VIEW in window OS, with INDENT with the indent of each; whether it did.
    pub(super) fn put_piece(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        view: Obj<ViewModel>,
        goes: &Goes,
        indent: bool,
    ) -> villa::Result<bool> {
        let docs = self.docs.documents();
        let parts = goes.parts_at(docs, view, indent);
        let place = docs.paste_place(view)?;
        let mut later = self.pastes.places();
        later.extend(self.later.places());
        let text = (&*goes.row.text, parts.as_deref());
        let went = docs.paste_parts(b, &mut self.engine, &place, text, &mut later)?;
        if went {
            self.note_paste(os, view, hash(&goes.row.text), goes.id);
        }
        self.edited(os, view);
        Ok(went)
    }

    /// The last paste in view VIEW is undone; whether there was one to undo.
    pub(super) fn take_back(
        &mut self,
        b: &saman::Blocking,
        view: Obj<ViewModel>,
    ) -> villa::Result<bool> {
        let docs = self.docs.documents();
        let done = docs.undo_text(b, &mut self.engine, view, false)?;
        Ok(matches!(done, skjal::Undone::Done(_)))
    }

    /// The view of tab TAB says WHY in the line under its text.
    pub(super) fn tell(&mut self, tab: u64, why: String) {
        if let Some(v) = self.clip.open.get_mut(&tab) {
            v.line.clone_from(&why);
            v.say(why);
        }
    }

    /// The clipboard has the selected piece, or the part of its text that is selected.
    pub(crate) fn copy_piece(&mut self, os: u64, tab: u64) -> villa::Result<Changed> {
        let docs = self.docs.docs();
        let own = self.piece_view(TabId(tab));
        let own = own.filter(|v| docs.keys_view(os) == Some(*v));
        let row = self.clip.open.get(&tab).and_then(View::row);
        let Some(row) = row.filter(|r| r.has_text()).cloned() else {
            return Ok(Changed::Nothing);
        };
        let docs = self.docs.documents();
        let part = match own {
            Some(view) => docs.copy_selection(view)?,
            None => None,
        };
        Ok(self.copy_row(os, &row, part))
    }

    /// The clipboard has the text of ROW, or PART of it.
    fn copy_row(&mut self, os: u64, row: &Row, part: Option<Taken>) -> Changed {
        let whole = part.is_none();
        let mut origin = row.origin.clone().unwrap_or(Origin::Field);
        let taken = match part {
            Some(part) => {
                if let Origin::File { line, .. } = &mut origin {
                    *line += part.line as u64;
                }
                part
            }
            None => {
                let taken = taken_of(row);
                self.docs.documents().on_clipboard(&taken);
                taken
            }
        };
        match row.id {
            RowId::Piece(id) if whole => self.copied_piece(os, id, &origin, &taken),
            _ => self.copied_from(os, skra::pieces::How::Copied, origin, &taken),
        };
        self.all_dirty()
    }

    /// There is no text to paste into: the clipboard has what would go in, for the view of tab TAB.
    fn copy_goes(&mut self, os: u64, tab: u64) -> villa::Result<Changed> {
        let Some(v) = self.clip.open.get(&tab) else {
            return Ok(Changed::Nothing);
        };
        let Some(goes) = self.goes(v, None) else {
            return Ok(Changed::Nothing);
        };
        let row = goes.row;
        if let Some(edit) = &v.edit {
            let same = edit.text == edit.row.text;
            let made = self.end_edit_of(tab, true);
            self.docs.documents().want_list(os, &page::tag(tab));
            if same {
                return Ok(self.copy_row(os, &row, None));
            }
            let Some((origin, private)) = self.origin_of_edit(&row) else {
                return Ok(Changed::Nothing);
            };
            let taken = taken_of(&row);
            self.docs.documents().on_clipboard(&taken);
            return Ok(match made {
                Some(id) => self.copied_piece(os, id, &origin, &taken),
                None => self.copied_made(os, origin, &taken, private),
            });
        }
        match goes.marks {
            0 => return self.copy_piece(os, tab),
            1 => {
                self.copy_row(os, &row, None);
            }
            _ => {
                // the disk may have a text of several pieces only when it has each of them
                let kept = |r: &&Row| r.memory.is_none() && matches!(r.id, RowId::Piece(_));
                let private = if self.marked(v).iter().all(kept) {
                    Private::Normal
                } else {
                    Private::Ignored
                };
                let taken = taken_of(&row);
                self.docs.documents().on_clipboard(&taken);
                let origin = row.origin.unwrap_or(Origin::Field);
                self.copied_made(os, origin, &taken, Some(private));
            }
        }
        self.clear_marks(os);
        Ok(self.all_dirty())
    }

    /// The selected piece goes. A pinned one goes only when the user said YES to the question.
    pub(super) fn delete_piece(&mut self, os: u64, tab: u64, yes: bool) {
        let Some(v) = self.clip.open.get_mut(&tab) else {
            return;
        };
        let Some(row) = v.row().cloned() else {
            return;
        };
        match row.id {
            RowId::Piece(id) if row.kind != Kind::Gone => {
                if row.pinned && !yes {
                    if v.asks != Some(Asks::Row(row.id)) {
                        (v.asks, v.naming) = (Some(Asks::Row(row.id)), None);
                        // the answer that changes nothing takes the keyboard
                        self.docs.documents().clear_focus(os);
                    }
                    return;
                }
                v.asks = None;
                v.say("Deleted. Enter brings it back.".to_owned());
                self.pieces.take(Act::Delete { id, view: tab });
                self.uncopy(os, &row.text);
                if yes {
                    self.docs.documents().want_list(os, &page::tag(tab));
                }
            }
            RowId::Deletion(..) => {
                if let Some(why) = v.still_in(&row) {
                    self.tell(tab, why);
                }
            }
            RowId::Piece(_) | RowId::NotKept => {}
        }
    }

    /// The user is asked one time before each piece with no pin goes.
    fn ask_delete_all(&mut self, b: &saman::Blocking, os: u64) -> villa::Result<Changed> {
        self.open_clipboard(b, os)?;
        let none = self.pieces.unpinned().is_empty();
        let Some(tab) = self.clip_tab(os) else {
            return Ok(self.all_dirty());
        };
        if none {
            self.tell(tab, "There is no piece to delete.".to_owned());
        } else if let Some(v) = self.clip.open.get_mut(&tab) {
            (v.asks, v.naming) = (Some(Asks::All), None);
            // the answer that changes nothing takes the keyboard
            self.docs.documents().clear_focus(os);
        }
        Ok(self.all_dirty())
    }

    /// Each piece with no pin goes, and nothing brings it back.
    fn delete_all(&mut self, os: u64, tab: u64) {
        let gone = self.pieces.unpinned();
        for (id, text) in &gone {
            self.pieces.take(Act::Joined(*id));
            self.uncopy(os, text);
        }
        let open: Vec<u64> = self.clip.open.keys().copied().collect();
        for view in open {
            self.pieces.take(Act::ViewClosed(view));
        }
        if let Some(v) = self.clip.open.get_mut(&tab) {
            v.asks = None;
            v.say("All pieces are deleted.".to_owned());
        }
        self.docs.documents().want_list(os, &page::tag(tab));
    }

    /// The page that deletes the text of the selected row everywhere.
    pub(super) fn delete_everywhere(&mut self, os: u64, tab: u64) -> villa::Result<Changed> {
        let row = self.clip.open.get(&tab).and_then(View::row);
        let Some(row) = row.filter(|r| r.has_text()) else {
            return Ok(Changed::Nothing);
        };
        let (text, from) = (row.text.to_string(), row.place().1.map(PathBuf::from));
        if is_small(tab) {
            self.close_small(os);
        }
        self.open_forget(os, Some(text), from)
    }

    /// The deleted piece of the row ARG, or the selected one, is in the list again.
    pub(super) fn bring_back(&mut self, tab: u64, arg: Option<AnyObj>) {
        let Some(v) = self.clip.open.get_mut(&tab) else {
            return;
        };
        let row = match arg {
            Some(it) => v.row_of(it),
            None => v.row().map(|r| r.id),
        };
        if let Some(RowId::Piece(id)) = row
            && let Some(id) = self.pieces.take(Act::BringBack { id, view: tab })
        {
            v.choose(RowId::Piece(id));
        }
    }

    /// The file that the selected piece is from opens at its line.
    pub(super) fn go_to_place(&mut self, os: u64, tab: u64) -> villa::Result<Changed> {
        let row = self.clip.open.get(&tab).and_then(View::row);
        let Some(row) = row.filter(|r| r.has_text()) else {
            return Ok(Changed::Nothing);
        };
        let Some(Origin::File {
            project,
            path,
            line,
            step,
        }) = &row.origin
        else {
            return Ok(Changed::Nothing);
        };
        let (path, line): (PathBuf, _) = (project.join(path), *line as usize);
        let step = *step;
        // a text that was cut or deleted is not there: its change is in the History
        let text = (row.kind == Kind::Copied).then(|| Arc::clone(&row.text));
        if is_small(tab) {
            self.close_small(os);
        }
        let done = self.open_for_user(os, &path, How::Pin)?;
        self.clip.place = self.current_tab(os).map(|tab| Place {
            tab,
            line,
            text,
            step,
        });
        Ok(done)
    }

    /// PATH opens in window OS, and shows LINE when it is read.
    pub(crate) fn open_at_line(
        &mut self,
        os: u64,
        path: &std::path::Path,
        line: u32,
    ) -> villa::Result<()> {
        self.open_for_user(os, path, How::Pin)?;
        self.clip.place = self.current_tab(os).map(|tab| Place {
            tab,
            line: line as usize,
            text: None,
            step: None,
        });
        Ok(())
    }

    /// The place that [`App::go_to_place`] asked for shows, when its file is read; whether it does now.
    pub(super) fn show_place(&mut self) -> bool {
        let Some(place) = self.clip.place.take() else {
            return false;
        };
        let (tab, line) = (place.tab, place.line);
        let Some(view) = self.view_of_tab(tab) else {
            // a file that could not be read says so in its place
            if self.first_read(tab).is_some() {
                self.clip.place = Some(place);
            }
            return false;
        };
        let docs = self.docs.documents();
        docs.goto_line(&mut self.engine, view, line, 0);
        let text = place.text.as_deref();
        let first = text.and_then(|t| t.lines().next()).map_or("", str::trim);
        let there = self.doc_of_tab(tab).is_some_and(|doc| {
            let there = self.docs.docs().text_doc(doc, |d| {
                let text = d.buffer();
                text.line_chars(line)
                    .is_some_and(|at| text.slice(at).contains(first))
            });
            there.unwrap_or(false)
        });
        let gone = place.step.is_some() || (place.text.is_some() && !there);
        if gone && !self.show_change(tab, place.step, first) && place.text.is_some() {
            self.notices.post(Notice {
                source: "clipboard".into(),
                level: Level::Info,
                title: "This text is not there now.".to_owned(),
                text: "The cursor is at the line where it was.".to_owned(),
                key: Some(DedupTag("clipboard:place".to_owned())),
                ..Notice::default()
            });
        }
        self.sync_chrome();
        true
    }

    /// Esc: a question is answered with no, an edit is dropped (after a question when its text changed) and a name is not
    /// given; then the last thing that opened closes, then the search is empty, then the keys go back to the target. The small
    /// list closes at once.
    fn step_back(&mut self, os: u64, tab: u64) {
        let Some(v) = self.clip.open.get_mut(&tab) else {
            return;
        };
        if v.naming.take().is_some() {
            self.docs.documents().want_list(os, &page::tag(tab));
            return;
        }
        if v.asks.is_some() {
            self.answer_no(os, tab);
            return;
        }
        if v.edit.is_some() {
            self.leave_edit(os, tab);
            return;
        }
        if v.small.is_some() {
            self.close_small(os);
            return;
        }
        let words = v.core.words;
        if std::mem::take(&mut v.text_open) {
            self.docs.documents().want_list(os, &page::tag(tab));
        } else if v.filters_open || v.more_open {
            (v.filters_open, v.more_open) = (false, false);
        } else if !self.engine.peek(words).is_empty() {
            self.engine
                .write(tafl::Origin::User, |w| words.set(w, String::new()));
        } else if let Some(target) = self.clip_target(os) {
            self.go_back_to(os, target.tab);
        }
    }

    /// The key EV in window OS, when its keys are in a Clipboard view; none when the view does nothing of its own with it.
    pub(crate) fn clip_key(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        ev: KeyEvent,
    ) -> Option<Changed> {
        if self.palette.at.is_some() {
            return None;
        }
        let tab = self.clip_at(os)?;
        let group = page::tag(tab);
        let plain = !ev.ctrl && !ev.alt && !ev.sup;
        let named = match ev.key {
            KeyCode::Named(n) if plain => Some(n),
            _ => None,
        };
        let v = self.clip.open.get_mut(&tab)?;
        let small = v.small.is_some();
        // any key ends what was said, and the wait of an Enter
        v.line.clear();
        v.enter = None;
        // (an Enter in the small list waits for the text of another program)
        v.opened &= small && named == Some(Named::Enter);
        let cell = v.core.text.clone();
        let reads = v.row().is_some_and(|r| r.has_text());
        let rows = v.has_rows();
        if self.names_piece(os) {
            let enter = named == Some(Named::Enter) && !ev.shift;
            return enter
                .then(|| self.run_id(b, os, "clipboard.name-yes", serde_json::Value::Null));
        }
        if self.edits_piece(os) {
            // a text that is edited has the keys of a file
            return None;
        }
        let docs = self.docs.documents();
        let nowhere = docs.focused(os).is_none() && docs.keys_view(os).is_none();
        if nowhere && !docs.focus_list(os, &group) {
            // the view is not drawn yet, and it gets the keys then
            let did = self.run_chord(b, os, ev);
            return Some(did.unwrap_or(Changed::Nothing));
        }
        let at = docs.focused(os).and_then(|b| docs.tag(b));
        let has = |tag: String| at.is_some_and(|t| *t == tag);
        let alone = has(page::alone(tab));
        let in_list = alone || has(page::list(tab));
        let on_button = has(page::button(tab));
        let in_field = docs.text_focused(os);
        let in_text = docs.keys_view(os).is_some();
        if small
            && !on_button
            && let Some(did) = self.small_key(b, os, ev)
        {
            return Some(did);
        }
        let docs = self.docs.documents();
        match named {
            Some(Named::Enter) if !ev.shift && (in_list || in_field || in_text) => {
                // only on what was on the screen
                if docs.focus_unseen(os) {
                    return Some(Changed::Nothing);
                }
                return Some(self.run_id(b, os, "clipboard.paste", serde_json::Value::Null));
            }
            Some(Named::Down) if !ev.shift && in_field && rows && !small => {
                docs.focus_list(os, &group);
                return Some(self.all_dirty());
            }
            Some(Named::Tab) if !ev.shift && alone && reads => {
                docs.focus_view(os, cell);
                if let Some(v) = self.clip.open.get_mut(&tab) {
                    v.text_open = true;
                }
                return Some(self.all_dirty());
            }
            Some(Named::Tab) => return None,
            Some(way @ (Named::Left | Named::Right)) if on_button => {
                let back = way == Named::Left;
                docs.walk_focus(os, back);
                let on = docs.focused(os).and_then(|b| docs.tag(b));
                if on.is_none_or(|t| *t != page::button(tab)) {
                    docs.walk_focus(os, !back);
                }
                return Some(self.all_dirty());
            }
            _ => {}
        }
        // it is no letter of a search
        if in_list && typed(&ev).is_some_and(|t| t == " ") {
            return Some(self.run_id(b, os, "clipboard.mark", serde_json::Value::Null));
        }
        self.run_chord(b, os, ev)
    }

    /// `edit.paste-deleted` in view VIEW of window OS: the text that was deleted last goes in. The clipboard stays as it is.
    pub(crate) fn paste_deleted(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        view: Obj<ViewModel>,
    ) -> villa::Result<Changed> {
        let Some(row) = self.newest_deletion() else {
            self.said.insert(os, "Nothing deleted yet.".to_owned());
            self.sync_chrome();
            return Ok(self.all_dirty());
        };
        self.put_piece(b, os, view, &Goes::of(row), false)?;
        Ok(self.all_dirty())
    }

    /// The History of the project looks for the words that the search of tab TAB does not find; whether it does.
    fn look_in_history(&mut self, os: u64, tab: u64) -> villa::Result<bool> {
        let v = self.clip.open.get(&tab);
        let Some(words) = v.and_then(|v| self.words_for_history(v)) else {
            return Ok(false);
        };
        if is_small(tab) {
            self.close_small(os);
        }
        self.open_past_page(os, &words)?;
        Ok(true)
    }

    /// Whether VIEW shows the text of a piece or an older text of a file, which takes no edit and is no file.
    pub(crate) fn is_piece(&self, view: Obj<ViewModel>) -> bool {
        self.tab_of_piece(view).is_some() || self.tab_of_past(view).is_some()
    }
}

macro_rules! clip_command {
    ($id:literal, $title:literal, $doc:literal, $exposure:ident $(, $group:expr)?) => {
        bod::command! {
            id: $id,
            title: $title,
            doc: $doc,
            args: bod::ArgSpec::NONE,
            exposure: bod::Exposure::$exposure,
            $(group: $group,)?
            handler: |_cx, _args| Ok(json!({ "clipboard": $id })),
        }
    };
}

clip_command!(
    "clipboard.open",
    "Open the Clipboard",
    "Show what you copied, cut and deleted, in a tab of this window. The keys go to its list.",
    Palette,
    bod::Group::at(bod::Menu::View, 1, 2)
);
clip_command!(
    "history.pause",
    "Keep nothing new, or keep again",
    "Stop keeping what you copy, cut and delete, in all windows, or start again. The end of drgnx ends the pause too.",
    Palette
);
clip_command!(
    "clipboard.look-in-history",
    "Look in History",
    "Look for the words of the search in the older changes of all files of the project. Enter does it too when no piece has them.",
    KeyOnly
);
clip_command!(
    "clipboard.paste",
    "Paste the piece",
    "Put the selected piece, the marked ones, or the text that you edit in at the cursors of the text that you worked in last, and go there. A deleted piece comes back. With no such text the piece is copied.",
    KeyOnly
);
clip_command!(
    "clipboard.paste-stay",
    "Paste the piece and stay",
    "Put the selected piece in at the cursors of the text that you worked in last. The keys stay in the Clipboard.",
    KeyOnly
);
clip_command!(
    "clipboard.replace",
    "Replace the last paste",
    "Directly after a paste, put the selected piece in its place.",
    KeyOnly
);
clip_command!(
    "clipboard.indent",
    "Indent as here, or as copied",
    "Paste the lines of a piece with the indent of the place where they go in, or as they were copied.",
    KeyOnly
);
clip_command!(
    "clipboard.choose",
    "Select the piece",
    "Select the piece that was clicked. A double click pastes it.",
    KeyOnly
);
clip_command!(
    "clipboard.copy",
    "Copy the piece",
    "Put the selected piece on the clipboard, or the part of its text that is selected.",
    KeyOnly
);
clip_command!(
    "clipboard.mark",
    "Mark the piece",
    "Give the selected piece a mark, or take its mark away. A paste puts the marked pieces in, in the order of their marks: one at each cursor when there are as many cursors.",
    KeyOnly
);
clip_command!(
    "clipboard.pin",
    "Pin the piece",
    "Pin the selected piece, or take its pin away. A pinned piece stays until you delete it.",
    KeyOnly
);
clip_command!(
    "clipboard.name",
    "Name the piece",
    "Give the selected piece a name. That pins it too.",
    KeyOnly
);
clip_command!(
    "clipboard.name-yes",
    "Save the name",
    "Give the piece the name that you typed. With an empty name it has none.",
    KeyOnly
);
clip_command!(
    "clipboard.edit",
    "Edit the piece",
    "Change the text of the selected piece. The result is a new piece, and the old one stays.",
    KeyOnly
);
clip_command!(
    "clipboard.delete",
    "Delete the piece",
    "Take the selected piece away, from the disk too. It can come back until you close the Clipboard.",
    KeyOnly
);
clip_command!(
    "clipboard.delete-yes",
    "Say yes to the delete",
    "Say yes to the question before a pinned piece goes, or before all pieces go.",
    KeyOnly
);
clip_command!(
    "clipboard.delete-no",
    "Say no to the delete",
    "Say no to the question before a pinned piece goes, or before all pieces go.",
    KeyOnly
);
clip_command!(
    "clipboard.delete-all",
    "Delete all pieces",
    "Delete each piece of the clipboard that is not pinned, from the disk too. drgnx asks one time, with their number.",
    Palette
);
clip_command!(
    "clipboard.delete-everywhere",
    "Delete the text everywhere",
    "Show each place where drgnx has the text of the selected row, and delete it at the places that you select.",
    KeyOnly
);
clip_command!(
    "clipboard.bring-back",
    "Bring back",
    "Put the deleted piece in the list again.",
    KeyOnly
);
clip_command!(
    "clipboard.show-place",
    "Show the place",
    "Open the file that the selected piece is from, at its line.",
    KeyOnly
);
clip_command!(
    "clipboard.back",
    "Leave the Clipboard",
    "Close what is open in the Clipboard, then empty its search, then go back to the text that you worked in last.",
    KeyOnly
);
clip_command!(
    "clipboard.next",
    "Next piece",
    "Select the piece below.",
    KeyOnly
);
clip_command!(
    "clipboard.previous",
    "Previous piece",
    "Select the piece above.",
    KeyOnly
);
clip_command!(
    "clipboard.filters",
    "Show the filters",
    "Show or hide the filters of a narrow Clipboard.",
    KeyOnly
);
clip_command!(
    "clipboard.more",
    "Show more buttons",
    "Show or hide the other buttons of a narrow Clipboard.",
    KeyOnly
);
clip_command!(
    "clipboard.text-back",
    "Back to the list",
    "Show the list of a narrow Clipboard again, in place of the text of the piece.",
    KeyOnly
);
clip_command!(
    "clipboard.filter-all",
    "All pieces",
    "Show all the pieces in the Clipboard.",
    KeyOnly
);
clip_command!(
    "clipboard.filter-copied",
    "Copied pieces",
    "Show only what was copied or cut.",
    KeyOnly
);
clip_command!(
    "clipboard.filter-deleted",
    "Deleted text",
    "Show only what was deleted.",
    KeyOnly
);
clip_command!(
    "clipboard.filter-outside",
    "Pieces from outside",
    "Show only what came from other programs.",
    KeyOnly
);
clip_command!(
    "clipboard.filter-pinned",
    "Pinned pieces",
    "Show only the pieces that you pinned.",
    KeyOnly
);
clip_command!(
    "clipboard.all-projects",
    "Pieces of all projects",
    "Show the pieces of all projects in the Clipboard.",
    KeyOnly
);
clip_command!(
    "clipboard.this-project",
    "Pieces of this project",
    "Show only the pieces of the project of this window.",
    KeyOnly
);
clip_command!(
    "clipboard.outside-switch",
    "Keep the copies of other programs",
    "Also keep the newest copy of other programs when you come back to drgnx, or stop that. It changes the setting `clipboard.outside`.",
    KeyOnly
);
