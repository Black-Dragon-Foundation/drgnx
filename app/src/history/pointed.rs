//! A step of the history that a menu is about: the one that was clicked, by its id, whatever is selected
//! ([`crate::menus`]); and the history of a file that is not the one that shows.

use std::path::{Path, PathBuf};

use mynd::view::ViewModel;
use mynd::{BlockId, Obj};
use smidja::TabId;
use tafl::AnyObj;

use super::act::NONE_KEPT;
use super::job::RowId;
use super::page;
use super::view::{Pending, Start};
use super::words::Mode;
use crate::frame::{App, Changed};

/// What a menu has to know of a step.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Facts {
    /// It is a change, and not a moment.
    pub change: bool,
    pub undone: bool,
    /// It stands on the page of a project, which only opens its file.
    pub project: bool,
}

impl App {
    /// The step that the object IT of window OS shows, and the tab of its view. None while its view asks.
    pub(crate) fn step_at(&self, os: u64, it: AnyObj) -> Option<(u64, RowId)> {
        let mut open = self.past.open.iter().filter(|(_, v)| v.os == os);
        let (tab, v, row) = open.find_map(|(tab, v)| Some((*tab, v, v.key_of(it)?)))?;
        v.asks.is_none().then_some((tab, row))
    }

    /// The selected step of the History view that has the keys of window OS, and the block of its row.
    pub(crate) fn step_with_keys(&self, os: u64) -> Option<(u64, RowId, Option<BlockId>)> {
        let tab = self.past_at(os)?;
        let v = self.past.open.get(&tab).filter(|v| v.asks.is_none())?;
        let (rows, at) = v.rows();
        let at = at?;
        let docs = self.docs.docs();
        let list = docs.tagged(os, &page::list(tab)).first().copied();
        let block = list
            .zip(v.object_at(at))
            .and_then(|(l, o)| docs.item_block(l, o.key()));
        Some((tab, rows[at].key.clone(), block))
    }

    /// The step ROW of tab TAB, while its view has it.
    pub(crate) fn step_facts(&self, tab: u64, row: &RowId) -> Option<Facts> {
        let v = self.past.open.get(&tab)?;
        let item = v.rows().0.iter().find(|i| i.key == *row)?;
        Some(Facts {
            change: item.is_change(),
            undone: item.undone,
            project: v.file.is_none(),
        })
    }

    /// The step ROW of tab TAB is the selected one of its view.
    pub(crate) fn choose_step(&mut self, tab: u64, row: &RowId) {
        if let Some(v) = self.past.open.get_mut(&tab)
            && v.picked.as_ref() != Some(row)
        {
            v.pick(Some(row.clone()));
        }
    }

    /// The command ID on the step ROW of tab TAB in window OS, whatever is selected there: the text goes back to it, it is
    /// taken out, or it is compared. The text of it is made first, when it is not there yet.
    pub(crate) fn act_on_step(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        (tab, row): (u64, &RowId),
        id: &str,
    ) -> villa::Result<Changed> {
        let gone = || villa::Error::not_found("This step is not in the history any more.");
        self.step_facts(tab, row).ok_or_else(gone)?;
        let v = self.past.open.get_mut(&tab).ok_or_else(gone)?;
        let mode = match id {
            "history.mode-go-back" => Mode::GoBack,
            "history.mode-take-out" => Mode::TakeOut,
            "history.mode-compare" => Mode::Compare,
            _ => return Err(villa::Error::unavailable("The editor cannot do this yet.")),
        };
        if v.picked.as_ref() != Some(row) || v.mode != mode {
            v.pick(Some(row.clone()));
            v.mode = mode;
        }
        self.keys_to_past(os, tab);
        if mode == Mode::Compare {
            return Ok(self.all_dirty());
        }
        let settled = self.settle_past(tab);
        self.act_past(b, os, tab, settled)
    }

    /// The history of the file of tab TAB shows in window OS, of what is selected in view VIEW when there is one. One that
    /// shows already stays at its step, and gets the keys.
    pub(crate) fn show_history_of(
        &mut self,
        os: u64,
        tab: TabId,
        view: Option<Obj<ViewModel>>,
    ) -> villa::Result<Changed> {
        if !self.has_history() {
            return Err(villa::Error::unavailable(NONE_KEPT));
        }
        self.work_in_tab(os, tab);
        if self.past.has(tab.0) {
            self.keys_to_past(os, tab.0);
            return Ok(self.all_dirty());
        }
        let start = Start {
            part: view.and_then(|v| self.part_of(v, false)),
            ..Start::default()
        };
        match (self.path_of_tab(tab), self.view_of_tab(tab)) {
            (Some(file), Some(_)) => {
                self.end_compare(tab);
                self.show_past(os, tab, file, start);
            }
            // its text is still read
            _ => self.past.pending = Some((tab, Pending::History(start))),
        }
        Ok(self.all_dirty())
    }

    /// The tab of the History view whose head has the tag TAG, and the file that it names. None while the view asks.
    pub(crate) fn history_of_head(&self, tag: &str) -> Option<(u64, PathBuf)> {
        let mut open = self.past.open.iter();
        let (tab, v) = open.find(|(tab, _)| page::head(**tab) == tag)?;
        let file = v.file.clone().filter(|_| v.asks.is_none())?;
        Some((*tab, file))
    }

    /// The file that the head of the History view of tab TAB names.
    pub(crate) fn file_of_history(&self, tab: u64) -> Option<PathBuf> {
        self.past.open.get(&tab)?.file.clone()
    }

    /// The user is asked, in the view of tab TAB, whether the history of the file PATH goes.
    pub(crate) fn ask_forget_file(
        &mut self,
        os: u64,
        tab: u64,
        path: &Path,
    ) -> villa::Result<Changed> {
        let v = self.past.open.get_mut(&tab);
        let v = v.filter(|v| v.file.as_deref() == Some(path));
        let gone = || villa::Error::not_found("The history of this file does not show any more.");
        let v = v.ok_or_else(gone)?;
        v.asks = Some((path.to_path_buf(), false));
        v.enter = false;
        // the answer that changes nothing takes the keys
        self.docs.documents().clear_focus(os);
        Ok(self.all_dirty())
    }
}
