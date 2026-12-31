//! What the user does in a History view: its commands, its keys, and what goes into the text. A click waits in
//! [`super::view::Pasts`] until the turn has the token for an edit ([`App::run_pasts`]), and so does a text that a thread
//! made ([`Ready`]).

use std::ops::Range;
use std::path::{Path, PathBuf};

use lykill::{KeyCode, KeyEvent, Named};
use mynd::view::ViewModel;
use mynd::{Obj, TextEv};
use serde_json::json;
use skjal::Sel;
use skjal::history::Picture;
use skra::{EventId, Made};
use smidja::{How, OpenOpts, Ref, TabId};
use vefr::{Anchor, Bias, Edit, Rope};

use super::job::{Goes, Job, Newest, RowId, Taken, Text, Want, What};
use super::page;
use super::said;
use super::view::{Pending, Press, Span, Start};
use super::words::Mode;
use crate::edit::now_ms;
use crate::frame::{App, Changed};
use crate::keys::typed;
use crate::strip::name_of;

/// The kind of the page of a project ([`crate::workbench::declarations`]).
pub(crate) const PAGE: &str = "history";

/// A text that changes all the time is looked at so many times for one key.
const TRIES: u32 = 3;

pub(super) const NONE_KEPT: &str = "This editor keeps no history.";
const NO_FILE: &str = "Open a file first.";
const NO_PROJECT: &str = "No project is open.";

/// The edits that a thread made for a text.
pub(super) struct Ready {
    os: u64,
    view: Obj<ViewModel>,
    /// The version of the text that they are for.
    version: u64,
    edits: Vec<Edit>,
    what: Step,
    tries: u32,
}

enum Step {
    /// The text of the file's last save.
    Saved,
    /// The newest change of the selection goes: its undo steps.
    Part(Vec<EventId>),
}

impl Step {
    fn command(&self) -> &'static str {
        match self {
            Step::Saved => "history.last-save",
            Step::Part(_) => "edit.undo-in-selection",
        }
    }
}

impl App {
    /// The command ID was pressed in window OS: the turn does it.
    pub(crate) fn past_press(&mut self, os: u64, id: &str) -> Changed {
        self.past.presses.push_back(Press {
            os,
            id: id.to_owned(),
        });
        self.all_dirty()
    }

    /// The presses and the texts that wait are done, in order.
    pub(crate) fn run_pasts(&mut self, b: &saman::Blocking) -> Changed {
        let mut out = Changed::Nothing;
        while let Some(p) = self.past.presses.pop_front() {
            let done = self.history_command(b, p.os, &p.id);
            let did = done.unwrap_or_else(|e| self.command_failed_in(p.os, &p.id, &e));
            if did != Changed::Nothing {
                out = did;
            }
        }
        while let Some(r) = self.past.ready.pop_front() {
            let (os, id) = (r.os, r.what.command());
            let done = self.put_ready(b, r);
            out = done.unwrap_or_else(|e| {
                self.past.undo = None;
                self.command_failed_in(os, id, &e)
            });
        }
        out
    }

    /// The command ID of the History in window OS.
    pub(crate) fn history_command(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        id: &str,
    ) -> villa::Result<Changed> {
        match id {
            "history.open" => return self.open_past(os),
            "history.open-project" => return self.open_past_page(os, ""),
            "history.last-save" => return self.last_save(os, 0),
            "history.forget-file" => return self.ask_forget(os, false),
            "history.forget-project" => return self.ask_forget(os, true),
            _ => {}
        }
        let not_open = || villa::Error::invalid("History is not open in this window.");
        let tab = self.past_at(os).ok_or_else(not_open)?;
        // an act is on what is selected and asked now
        let settled = self.settle_past(tab);
        let v = self.past.open.get_mut(&tab).ok_or_else(not_open)?;
        if v.asks.is_some() && !matches!(id, "history.back" | "history.forget-yes") {
            return Ok(Changed::Nothing);
        }
        match id {
            "history.choose" => {}
            "history.act" => return self.act_past(b, os, tab, settled),
            "history.leave-place" => self.choose_place(os, tab, false),
            "history.take-old" => self.choose_place(os, tab, true),
            "history.back" => self.past_back(os, tab),
            "history.forget-yes" => self.forget_past(os, tab),
            "history.more" => v.more = !v.more,
            "history.older" => self.step_past(tab, false, false),
            "history.newer" => self.step_past(tab, true, false),
            "history.next-mark" => self.step_past(tab, false, true),
            "history.previous-mark" => self.step_past(tab, true, true),
            "history.next-place" => self.go_to_spot(tab, false),
            "history.previous-place" => self.go_to_spot(tab, true),
            "history.mode-go-back" => self.past_mode(tab, |_| Mode::GoBack),
            "history.mode-take-out" => self.past_mode(tab, |_| Mode::TakeOut),
            "history.mode-compare" => self.past_mode(tab, |_| Mode::Compare),
            "history.mode-next" => self.past_mode(tab, |m| beside(m, false)),
            "history.mode-previous" => self.past_mode(tab, |m| beside(m, true)),
            "history.scope-selection" => self.past_span(tab, Span::Selection),
            "history.scope-file" => self.past_span(tab, Span::File),
            "history.scope-project" => self.past_span(tab, Span::Project),
            _ => return Err(villa::Error::unavailable("The editor cannot do this yet.")),
        }
        Ok(self.all_dirty())
    }

    /// The file that shows in window OS, with its tab and its view.
    fn current_file(&mut self, os: u64) -> Option<(TabId, PathBuf, Obj<ViewModel>)> {
        let win = *self.wins.get(&os)?;
        let snap = self.workbench.snapshot(&mut self.engine);
        let tab = crate::nav::shown_tab(snap.parts(), win)?;
        Some((tab, self.path_of_tab(tab)?, self.view_of_tab(tab)?))
    }

    /// `history.open`: the changes of the file of window OS, or of the lines that are selected. The same key again goes to
    /// the next older one.
    fn open_past(&mut self, os: u64) -> villa::Result<Changed> {
        if let Some(tab) = self.past_at(os) {
            self.settle_past(tab);
            self.step_past(tab, false, false);
            return Ok(self.all_dirty());
        }
        let docs = self.docs.docs();
        if docs.text_focused(os) && docs.keys_view(os).is_none() {
            return Ok(self.say(os, "This field has no history."));
        }
        if !self.has_history() {
            return Err(villa::Error::unavailable(NONE_KEPT));
        }
        let Some((tab, file, view)) = self.current_file(os) else {
            return match self.project_at(os) {
                Some(_) => self.open_past_page(os, ""),
                None => Err(villa::Error::invalid(NO_FILE)),
            };
        };
        let start = Start {
            part: self.part_of(view, false),
            ..Start::default()
        };
        self.end_compare(tab);
        self.show_past(os, tab, file, start);
        Ok(self.all_dirty())
    }

    /// `history.open-project`: the page with the changes of all files of the project, in window OS, which looks for WORDS.
    pub(crate) fn open_past_page(&mut self, os: u64, words: &str) -> villa::Result<Changed> {
        if !self.has_history() {
            return Err(villa::Error::unavailable(NONE_KEPT));
        }
        if self.project_at(os).is_none() {
            return Err(villa::Error::invalid(NO_PROJECT));
        }
        let before = self.current_tab(os);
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
        let tab = self.current_tab(os);
        let v = tab.and_then(|tab| self.past.open.get_mut(&tab.0));
        let (Some(tab), Some(v)) = (tab, v) else {
            return Err(villa::Error::internal("The page has no place."));
        };
        if before != Some(tab) {
            v.back = before;
        }
        v.asks = None;
        let field = v.core.words;
        let words = words.to_owned();
        self.engine
            .write(tafl::Origin::Model, |w| field.set(w, words));
        self.keys_to_past(os, tab.0);
        Ok(self.all_dirty())
    }

    /// Tab TAB shows where its text of before went: at the change STEP, or else at the newest one with WORDS. Not when the
    /// file has no history.
    pub(crate) fn show_change(&mut self, tab: TabId, step: Option<EventId>, words: &str) -> bool {
        let file = self.file_of_tab(tab).map(|(os, p)| (os, p.to_path_buf()));
        let kept = self.history.as_ref().is_some_and(|h| h.kept());
        let Some((os, file)) =
            file.filter(|(_, p)| kept && !self.is_private(p) && !super::is_off(self.settings(), p))
        else {
            return false;
        };
        let start = Start {
            picked: step.map(|id| RowId {
                path: file.clone(),
                what: What::Run(id),
            }),
            words: words.to_owned(),
            ..Start::default()
        };
        self.end_compare(tab);
        self.show_past(os, tab, file, start);
        true
    }

    /// What waited for a file that is read now is done; whether something was.
    pub(super) fn show_pending(&mut self, b: &saman::Blocking) -> bool {
        let Some((tab, what)) = self.past.pending.take() else {
            return false;
        };
        let (view, file) = (self.view_of_tab(tab), self.file_of_tab(tab));
        let file = file.map(|(os, p)| (os, p.to_path_buf()));
        let (Some(view), Some((os, file))) = (view, file) else {
            // a file that could not be read says so in its place
            if self.first_read(tab).is_some() {
                self.past.pending = Some((tab, what));
            }
            return false;
        };
        match what {
            Pending::History(start) => {
                self.end_compare(tab);
                self.show_past(os, tab, file, start);
            }
            Pending::Fill(ins) => {
                let edits = vec![Edit { at: 0, del: 0, ins }];
                if let Err(e) = self.fill(b, view, edits) {
                    self.command_failed_in(os, "history.act", &e);
                }
                self.edited(os, view);
            }
        }
        true
    }

    /// The empty text in view VIEW takes EDITS. One that has a text already stays as it is.
    fn fill(
        &mut self,
        b: &saman::Blocking,
        view: Obj<ViewModel>,
        edits: Vec<Edit>,
    ) -> villa::Result<()> {
        let docs = self.docs.documents();
        let doc = docs.view_doc(view)?;
        let empty = |d: &skjal::Document| {
            let text = d.buffer();
            (text.len_chars() == 0).then(|| text.local_version())
        };
        let version = docs.text_doc(doc, empty)?;
        let went = match version {
            Some(version) => {
                let step = (edits, Made::GoneBack);
                docs.change_text(b, &mut self.engine, view, version, step)?
            }
            None => false,
        };
        if went {
            Ok(())
        } else {
            Err(villa::Error::refused(
                "The new file has a text already. Nothing was changed.",
            ))
        }
    }

    /// The part of the text in view VIEW that is selected, from the first cursor to the last one: whole lines when it is
    /// more than one. With LINE a cursor with no selection gives its line.
    pub(super) fn part_of(&self, view: Obj<ViewModel>, line: bool) -> Option<(Anchor, Anchor)> {
        let (from, to) = self.selected_in(view)?;
        if from == to && !line {
            return None;
        }
        let docs = self.docs.docs();
        let part = docs.text_doc(docs.view_doc(view).ok()?, |d| {
            let text = d.buffer();
            let (first, last) = (text.line_of_char(from), text.line_of_char(to));
            if first == last && from != to {
                return Some((from, to));
            }
            // a selection that ends at the start of a line has nothing of it
            let ends = first != last && text.line_chars(last)?.start == to;
            let next = if ends { last } else { last + 1 };
            let end = text.line_chars(next).map_or(text.len_chars(), |l| l.start);
            Some((text.line_chars(first)?.start, end))
        });
        self.anchors(view, part.ok()??)
    }

    /// The first and the last char of what is selected in view VIEW.
    fn selected_in(&self, view: Obj<ViewModel>) -> Option<(usize, usize)> {
        let docs = self.docs.docs();
        let sels = docs.cursors_of(view, docs.user_writer()).ok()?;
        let from = sels.iter().map(|s| s.anchor.min(s.head)).min()?;
        let to = sels.iter().map(|s| s.anchor.max(s.head)).max()?;
        Some((from, to))
    }

    fn anchors(
        &self,
        view: Obj<ViewModel>,
        (from, to): (usize, usize),
    ) -> Option<(Anchor, Anchor)> {
        let docs = self.docs.docs();
        let both = docs.text_doc(docs.view_doc(view).ok()?, |d| {
            let text = d.buffer();
            (text.anchor(from, Bias::Left), text.anchor(to, Bias::Right))
        });
        both.ok()
    }

    /// The view of tab TAB goes to the next row that is older, or NEWER; with MARKS only to moments.
    fn step_past(&mut self, tab: u64, newer: bool, marks: bool) {
        let Some(v) = self.past.open.get_mut(&tab) else {
            return;
        };
        let (rows, at) = v.rows();
        let is = |i: &usize| !marks || !rows[*i].is_change();
        let next = match at {
            None => (0..rows.len()).find(is),
            Some(at) if newer => (0..at).rev().find(is),
            Some(at) => (at + 1..rows.len()).find(is),
        };
        if let Some(key) = next.map(|i| rows[i].key.clone()) {
            v.pick(Some(key));
        }
    }

    /// The text of tab TAB goes to the next place that is different, or BACK to the one before.
    fn go_to_spot(&mut self, tab: u64, back: bool) {
        let Some(v) = self.past.open.get_mut(&tab) else {
            return;
        };
        let Some(done) = v.done.clone() else { return };
        let spots = &done.look.picture.spots;
        if spots.is_empty() {
            return;
        }
        v.spot = (v.spot + if back { spots.len() - 1 } else { 1 }) % spots.len();
        let line = spots[v.spot].lines.start;
        if let Some(view) = v.core.text.get() {
            let docs = self.docs.documents();
            docs.goto_line(&mut self.engine, view, line, 0);
        }
    }

    fn past_mode(&mut self, tab: u64, to: impl Fn(Mode) -> Mode) {
        if let Some(v) = self.past.open.get_mut(&tab)
            && v.span != Span::Project
        {
            v.mode = to(v.mode);
            v.look_anew();
        }
    }

    fn past_span(&mut self, tab: u64, span: Span) {
        let text = self.view_of_tab(TabId(tab));
        let part = text.and_then(|view| self.part_of(view, true));
        let Some(v) = self.past.open.get_mut(&tab) else {
            return;
        };
        // the page of a project has no file
        if v.file.is_none() || v.span == span {
            return;
        }
        if span == Span::Selection {
            v.part = v.part.or(part);
            if v.part.is_none() {
                return;
            }
        }
        v.span = span;
        v.look_anew();
        v.select = true;
    }

    /// Right opens the changes of the selected row of tab TAB, and Left (CLOSE) closes them.
    fn open_row(&mut self, tab: u64, close: bool) {
        let Some(v) = self.past.open.get_mut(&tab) else {
            return;
        };
        let (rows, Some(at)) = v.rows() else { return };
        let over = (0..=at).rev().find(|i| !rows[*i].nested).unwrap_or(at);
        let (key, parts) = (rows[over].key.clone(), rows[over].parts);
        if !close {
            if parts {
                v.parts.insert(key);
            }
        } else if v.parts.remove(&key) && over != at {
            v.pick(Some(key));
        }
    }

    /// Enter in the view of tab TAB, or its button.
    pub(super) fn act_past(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        tab: u64,
        settled: bool,
    ) -> villa::Result<Changed> {
        let lines = self.picked_lines(os, tab);
        let Some(v) = self.past.open.get_mut(&tab) else {
            return Ok(Changed::Nothing);
        };
        if std::mem::take(&mut v.look_again) {
            return Ok(self.all_dirty());
        }
        if !settled {
            v.enter = true;
            return Ok(self.all_dirty());
        }
        if v.look().is_some_and(|l| !l.asks.is_empty()) {
            self.choose_place(os, tab, false);
            return Ok(self.all_dirty());
        }
        self.do_past(b, os, tab, lines)
    }

    /// The lines of the picture in tab TAB that are selected, when it has the keys.
    fn picked_lines(&self, os: u64, tab: u64) -> Option<Range<usize>> {
        let docs = self.docs.docs();
        let view = self.past_text(TabId(tab))?;
        if docs.keys_view(os) != Some(view) {
            return None;
        }
        let (from, to) = self.selected_in(view).filter(|(from, to)| from != to)?;
        let lines = docs.text_doc(docs.view_doc(view).ok()?, |d| {
            let text = d.buffer();
            let (first, last) = (text.line_of_char(from), text.line_of_char(to));
            let ends = first != last && text.line_chars(last)?.start == to;
            Some(first..if ends { last } else { last + 1 })
        });
        lines.ok()?
    }

    /// What the button of tab TAB says is done; with LINES only for these lines of the picture.
    pub(super) fn do_past(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        tab: u64,
        lines: Option<Range<usize>>,
    ) -> villa::Result<Changed> {
        let done = self.past.open.get(&tab).and_then(|v| v.done.clone());
        let Some(done) = done.filter(|d| d.look.can()) else {
            return Ok(Changed::Nothing);
        };
        let look = &done.look;
        match &look.goes {
            Goes::Nothing => Ok(Changed::Nothing),
            Goes::Open => {
                let Some(key) = look.key.clone() else {
                    return Ok(Changed::Nothing);
                };
                let path = key.path.clone();
                let start = Start {
                    picked: Some(key),
                    ..Start::default()
                };
                self.open_for_user(os, &path, How::Pin)?;
                let tab = self.current_tab(os);
                self.past.pending = tab.map(|t| (t, Pending::History(start)));
                Ok(self.all_dirty())
            }
            Goes::Make(text) => {
                if let Some(key) = &look.key {
                    self.make_again(os, key.path.clone(), text.clone());
                }
                Ok(self.all_dirty())
            }
            Goes::Text => {
                let (Text::File { path, version, .. }, Some(view)) =
                    (&done.want.text, self.view_of_tab(TabId(tab)))
                else {
                    return Ok(Changed::Nothing);
                };
                if let Some(said) = self.refuse_edit(view) {
                    return Ok(said);
                }
                let edits = look.picture.edits(lines.as_ref());
                if edits.is_empty() {
                    return Ok(Changed::Nothing);
                }
                let out = look.mode == Mode::TakeOut;
                let made = if out { Made::TakenOut } else { Made::GoneBack };
                let docs = self.docs.documents();
                let step = (edits, made);
                if !docs.change_text(b, &mut self.engine, view, *version, step)? {
                    // the text is another one now: the Enter waits for the picture of it
                    if let Some(v) = self.past.open.get_mut(&tab) {
                        v.enter = true;
                    }
                    return Ok(self.all_dirty());
                }
                if out && lines.is_none() {
                    self.note_taken(view, path, &look.heads);
                }
                self.end_past(tab);
                self.go_back_to(os, TabId(tab));
                Ok(self.edited(os, view))
            }
        }
    }

    /// The last step in view VIEW of the file PATH took the undo steps HEADS out.
    fn note_taken(&mut self, view: Obj<ViewModel>, path: &Path, heads: &[EventId]) {
        let docs = self.docs.docs();
        let me = docs.user_writer();
        let after = docs.view_doc(view).and_then(|doc| {
            docs.text_doc(doc, |d| {
                d.version().0.iter().find(|e| e.writer == me).copied()
            })
        });
        if let Ok(Some(after)) = after {
            let taken = self.past.taken.entry(path.to_path_buf()).or_default();
            taken.push(Taken {
                heads: heads.to_vec(),
                after,
            });
        }
    }

    /// The file PATH, which is not there any more, is made with no text; then it opens and TEXT goes in as one step that is
    /// not saved.
    fn make_again(&mut self, os: u64, path: PathBuf, text: String) {
        let made = path.clone();
        self.work_then(
            "app:history-make",
            move |b| {
                if let Some(dir) = made.parent() {
                    eitri::fs::create_dir_all(b, dir)?;
                }
                Ok(eitri::create_new(b, &made, 0o644)?)
            },
            move |app, made| app.made_again(os, &path, text, made),
        );
    }

    fn made_again(&mut self, os: u64, path: &Path, text: String, made: villa::Result<bool>) {
        if !self.windows.contains_key(&os) {
            return;
        }
        let opened = match made {
            Ok(true) => self.open_for_user(os, path, How::Pin),
            Ok(false) => {
                // the list says from now on that the file is there
                self.past.again += 1;
                let name = name_of(path);
                self.say(os, &format!("{name} is there again. Nothing was written."));
                return;
            }
            Err(e) => Err(e),
        };
        match opened {
            Ok(_) => {
                let tab = self.current_tab(os);
                self.past.pending = tab.map(|t| (t, Pending::Fill(text)));
                self.all_dirty();
            }
            Err(e) => {
                self.command_failed_in(os, "history.act", &e);
            }
        }
    }

    /// The place of tab TAB that waits takes the old text (TAKE), or stays as it is. The keys go to the next one, or to the
    /// list after the last one.
    fn choose_place(&mut self, os: u64, tab: u64, take: bool) {
        let Some(v) = self.past.open.get_mut(&tab) else {
            return;
        };
        let asks = v.look().map_or(&[][..], |l| &l.asks);
        let (Some(place), last) = (asks.first().map(|q| q.place), asks.len() == 1) else {
            return;
        };
        // the second key of two fast ones was not for a place that nobody saw
        if v.choices.contains_key(&place) {
            return;
        }
        v.choices.insert(place, take);
        let docs = self.docs.documents();
        if last {
            docs.want_list(os, &page::group(tab));
        } else {
            docs.clear_focus(os);
        }
    }

    /// Esc: the last thing that opened closes, then the search is empty, then the text is back.
    fn past_back(&mut self, os: u64, tab: u64) {
        let Some(v) = self.past.open.get_mut(&tab) else {
            return;
        };
        let words = v.core.words;
        if v.asks.take().is_some() {
            self.docs.documents().want_list(os, &page::group(tab));
        } else if std::mem::take(&mut v.more) {
            self.docs.documents().clear_focus(os);
        } else if !self.engine.peek(words).is_empty() {
            self.engine
                .write(tafl::Origin::User, |w| words.set(w, String::new()));
        } else {
            self.leave_past(os, tab);
        }
    }

    /// The view of tab TAB closes, and the keys go to the text; from the page of a project to the tab of before.
    fn leave_past(&mut self, os: u64, tab: u64) {
        let Some(v) = self.past.open.get(&tab) else {
            return;
        };
        let back = v.back;
        if v.file.is_some() {
            self.end_past(tab);
            return self.go_back_to(os, TabId(tab));
        }
        if let Err(r) = self.close_tab(os, TabId(tab)) {
            tracing::debug!("the page of the history was not closed: {r}");
            return;
        }
        let snap = self.workbench.snapshot(&mut self.engine);
        if let Some(back) = back.filter(|t| snap.parts().tabs.contains_key(t)) {
            self.go_back_to(os, back);
        }
    }

    /// The history of the file of window OS, or of its project (WHOLE), is deleted after one question in the foot of its
    /// view.
    fn ask_forget(&mut self, os: u64, whole: bool) -> villa::Result<Changed> {
        if !self.has_history() {
            return Err(villa::Error::unavailable(NONE_KEPT));
        }
        let here = self.past_at(os);
        let of_view = here.and_then(|tab| self.past.open.get(&tab)?.file.clone());
        let (tab, path) = if whole {
            let root = self.project_at(os).map(|p| p.root().to_path_buf());
            let root = root.ok_or_else(|| villa::Error::invalid(NO_PROJECT))?;
            if here.is_none() {
                self.open_past_page(os, "")?;
            }
            (here.or(self.current_tab(os).map(|t| t.0)), root)
        } else if let Some(file) = of_view {
            (here, file)
        } else {
            let file = self.current_file(os);
            let (tab, file, _) = file.ok_or_else(|| villa::Error::invalid(NO_FILE))?;
            self.end_compare(tab);
            self.show_past(os, tab, file.clone(), Start::default());
            (Some(tab.0), file)
        };
        if let Some(v) = tab.and_then(|tab| self.past.open.get_mut(&tab)) {
            v.asks = Some((path, whole));
            v.enter = false;
        }
        // the answer that changes nothing takes the keys
        self.docs.documents().clear_focus(os);
        Ok(self.all_dirty())
    }

    /// The history that the view of tab TAB asks about goes.
    fn forget_past(&mut self, os: u64, tab: u64) {
        let asks = self.past.open.get_mut(&tab).and_then(|v| v.asks.take());
        let (Some((path, whole)), Some(history)) = (asks, self.history.clone()) else {
            return;
        };
        self.docs.documents().want_list(os, &page::group(tab));
        let of = (!whole).then(|| path.clone());
        self.work_then(
            "app:history-forget",
            move |b| {
                Ok(if whole {
                    history.forget_project(b, &path)
                } else {
                    history.forget_file(b, &path)
                })
            },
            move |app, did| {
                let words = if matches!(did, Ok(true)) {
                    "The history is deleted."
                } else {
                    "The history could not be deleted."
                };
                said(&app.notices, words);
                app.past.again += 1;
                app.read_closed(of);
                app.all_dirty();
            },
        );
    }

    /// WORDS are in the status bar of window OS until the next key.
    fn say(&mut self, os: u64, words: &str) -> Changed {
        self.said.insert(os, words.to_owned());
        self.sync_chrome();
        self.all_dirty()
    }

    /// `history.last-save` in window OS: the text of the file's last save comes back, as one step.
    fn last_save(&mut self, os: u64, tries: u32) -> villa::Result<Changed> {
        let (_, _, view) = self
            .current_file(os)
            .ok_or_else(|| villa::Error::invalid(NO_FILE))?;
        if let Some(said) = self.refuse_edit(view) {
            return Ok(said);
        }
        let docs = self.docs.docs();
        let read = docs.text_doc(docs.view_doc(view)?, |d| {
            let text = d.buffer();
            let file = d
                .file_text()
                .filter(|_| crate::unsaved::is_unsaved(d.state()));
            (text.local_version(), text.rope().clone(), file.cloned())
        })?;
        let (version, now, Some(file)) = read else {
            return Ok(self.say(os, "Nothing changed since the last save."));
        };
        let back = self.back_here();
        saman::spawn_thread("app:last-save", move |_| {
            let text = |rope: Rope| {
                let text = String::from_utf8(rope.to_vec()?);
                text.map_err(|_| villa::Error::invalid("The file is no text."))
            };
            let made = text(now).and_then(|now| Ok(Picture::of(now, text(file)?).edits(None)));
            back.run(move |app| match made {
                Ok(edits) => app.past.ready.push_back(Ready {
                    os,
                    view,
                    version,
                    edits,
                    what: Step::Saved,
                    tries,
                }),
                Err(e) => {
                    app.command_failed_in(os, "history.last-save", &e);
                }
            });
        })
        .map_err(|e| villa::Error::internal(e.to_string()))?;
        Ok(self.all_dirty())
    }

    /// `edit.undo-in-selection` in view VIEW of window OS: the newest change of the user in the selected part goes, and all
    /// else stays. The key again goes further back.
    pub(crate) fn undo_in_selection(
        &mut self,
        os: u64,
        view: Obj<ViewModel>,
    ) -> villa::Result<Changed> {
        if let Some(more) = &mut self.past.undo {
            *more += 1;
            return Ok(Changed::Nothing);
        }
        self.look_for_newest(os, view, 0)
    }

    fn look_for_newest(
        &mut self,
        os: u64,
        view: Obj<ViewModel>,
        tries: u32,
    ) -> villa::Result<Changed> {
        let source = self.past_source();
        let source = source.ok_or_else(|| villa::Error::unavailable(NONE_KEPT))?;
        let path = self.file_of_view(view);
        let path = path.ok_or_else(|| villa::Error::invalid(NO_FILE))?;
        let part = self.selected_in(view).filter(|(from, to)| from != to);
        let Some((from, to)) = part else {
            self.past.undo = None;
            return Ok(self.say(os, "Nothing is selected."));
        };
        let docs = self.docs.docs();
        let doc = docs.view_doc(view)?;
        let (version, disk, rope) = docs.text_doc(doc, |d| {
            let text = d.buffer();
            (text.local_version(), d.disk(), text.rope().clone())
        })?;
        let taken = self.past.taken.get(&path).cloned().unwrap_or_default();
        let mut want = Want::of(Text::File {
            path,
            doc,
            version,
            disk,
        });
        want.part = Some(from..to);
        let job = Job {
            want,
            rope: Some(rope),
            source,
            taken,
            hub: std::sync::Arc::default(),
            before: None,
            now_ms: now_ms(),
            // one open file: no list of a project
            private: std::collections::BTreeSet::new(),
        };
        let back = self.back_here();
        saman::spawn_thread("app:undo-in-selection", move |b| {
            let got = job.newest(b);
            back.run(move |app| {
                let ready = |edits, heads| Ready {
                    os,
                    view,
                    version,
                    edits,
                    what: Step::Part(heads),
                    tries,
                };
                match got {
                    Ok(Newest::Edits(edits, heads)) => {
                        app.past.ready.push_back(ready(edits, heads))
                    }
                    other => app.not_undone(os, view, other),
                }
            });
        })
        .map_err(|e| villa::Error::internal(e.to_string()))?;
        self.past.undo.get_or_insert(0);
        Ok(self.all_dirty())
    }

    /// The newest change of the selection in view VIEW is not undone, as GOT says.
    fn not_undone(&mut self, os: u64, view: Obj<ViewModel>, got: villa::Result<Newest>) {
        self.past.undo = None;
        match got {
            Ok(Newest::Asks(key)) => {
                // it touches a later change: the user answers in History
                let start = Start {
                    picked: Some(key.clone()),
                    mode: Mode::TakeOut,
                    part: self.part_of(view, false),
                    ..Start::default()
                };
                if let Some(tab) = self.tab_of_view(view) {
                    self.end_compare(tab);
                    self.show_past(os, tab, key.path, start);
                }
                self.all_dirty();
            }
            Ok(_) => {
                self.say(os, "Nothing to undo in the selection.");
            }
            Err(e) => {
                self.command_failed_in(os, "edit.undo-in-selection", &e);
            }
        }
    }

    /// R goes into its text as one step. When the text is another one now, it is made again.
    fn put_ready(&mut self, b: &saman::Blocking, r: Ready) -> villa::Result<Changed> {
        let (os, view) = (r.os, r.view);
        let Some(tab) = self.tab_of_view(view) else {
            // its tab is closed
            self.past.undo = None;
            return Ok(Changed::Nothing);
        };
        self.end_compare(tab);
        let part = self.selected_in(view).and_then(|s| self.anchors(view, s));
        let made = match &r.what {
            Step::Saved => Made::GoneBack,
            Step::Part(_) => Made::TakenOut,
        };
        let docs = self.docs.documents();
        if !docs.change_text(b, &mut self.engine, view, r.version, (r.edits, made))? {
            let tries = r.tries + 1;
            if tries == TRIES {
                let why = "The text changes all the time. Nothing was changed.";
                return Err(villa::Error::refused(why));
            }
            return match r.what {
                Step::Saved => self.last_save(os, tries),
                Step::Part(_) => self.look_for_newest(os, view, tries),
            };
        }
        if let Step::Part(heads) = r.what {
            if let Some(path) = self.file_of_view(view) {
                self.note_taken(view, &path, &heads);
            }
            self.select_part(view, part);
            self.said.insert(os, "Undo in the selection".to_owned());
            if let Some(more) = self.past.undo.take().filter(|more| *more > 0) {
                self.past.undo = Some(more - 1);
                self.look_for_newest(os, view, 0)?;
            }
        }
        Ok(self.edited(os, view))
    }

    /// The text between the two places PART of view VIEW is selected.
    fn select_part(&mut self, view: Obj<ViewModel>, part: Option<(Anchor, Anchor)>) {
        let docs = self.docs.documents();
        let Some(((from, to), doc)) = part.zip(docs.view_doc(view).ok()) else {
            return;
        };
        let sel = docs.text_doc(doc, |d| {
            let text = d.buffer();
            let (anchor, head) = (text.resolve(&from).ok()?, text.resolve(&to).ok()?);
            Some(Sel { anchor, head })
        });
        let me = docs.user_writer();
        if let Ok(Some(sel)) = sel
            && let Err(e) = docs.set_cursors(&mut self.engine, view, me, &[sel])
        {
            tracing::warn!("the selection of an undo was not kept: {e}");
        }
    }

    /// The key EV in window OS, when its keys are in a History view; none when the view does nothing of its own with it.
    pub(crate) fn past_key(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        ev: KeyEvent,
    ) -> Option<Changed> {
        if self.palette.at.is_some() {
            return None;
        }
        let tab = self.past_at(os)?;
        let group = page::group(tab);
        let plain = !ev.ctrl && !ev.alt && !ev.sup;
        let named = match ev.key {
            KeyCode::Named(n) if plain => Some(n),
            _ => None,
        };
        let v = self.past.open.get_mut(&tab)?;
        // any key but Enter ends the wait of an Enter
        v.enter &= named == Some(Named::Enter);
        let asks = v.asks.is_some();
        let waits = v.look().is_some_and(|l| !l.asks.is_empty());
        let docs = self.docs.documents();
        let is_nowhere =
            |docs: &mynd::Documents| docs.focused(os).is_none() && docs.keys_view(os).is_none();
        if is_nowhere(docs) && !asks && !waits {
            // a narrow pane has no list: its strip has the keys with no focus
            docs.focus_list(os, &group);
        }
        let nowhere = is_nowhere(docs);
        let at = docs.focused(os).and_then(|b| docs.tag(b));
        let has = |tag: String| at.is_some_and(|t| *t == tag);
        let (in_list, on_button) = (has(page::list(tab)), has(page::button(tab)));
        let in_text = docs.keys_view(os).is_some();
        let in_field = !in_text && docs.text_focused(os);
        let run = |app: &mut App, id: &str| app.run_id(b, os, id, serde_json::Value::Null);
        match named {
            Some(Named::Enter) if !ev.shift => {
                // only on what was on the screen
                if docs.focus_unseen(os) || (asks && !on_button) {
                    return Some(Changed::Nothing);
                }
                return (!on_button).then(|| run(self, "history.act"));
            }
            Some(Named::Tab) if nowhere => {
                docs.walk_focus(os, ev.shift);
                return Some(self.all_dirty());
            }
            Some(Named::Tab) => return None,
            Some(way @ (Named::Left | Named::Right)) if on_button => {
                let back = way == Named::Left;
                if let Some((cmd, _)) = docs.choice_step(os, back) {
                    return Some(run(self, &cmd.to_string()));
                }
                docs.walk_focus(os, back);
                let on = docs.focused(os).and_then(|b| docs.tag(b));
                if on.is_none_or(|t| *t != page::button(tab)) {
                    docs.walk_focus(os, !back);
                }
                return Some(self.all_dirty());
            }
            _ if asks => return Some(self.run_chord(b, os, ev).unwrap_or(Changed::Nothing)),
            Some(way @ (Named::Left | Named::Right)) if !in_text => {
                let back = way == Named::Left;
                if ev.shift {
                    let id = if back {
                        "history.mode-previous"
                    } else {
                        "history.mode-next"
                    };
                    return Some(run(self, id));
                }
                if !in_field {
                    self.settle_past(tab);
                    self.open_row(tab, back);
                    return Some(self.all_dirty());
                }
            }
            Some(way @ (Named::Up | Named::Down)) if !ev.shift && !in_text && !in_list => {
                let id = if way == Named::Up {
                    "history.newer"
                } else {
                    "history.older"
                };
                return Some(run(self, id));
            }
            _ => {}
        }
        if let Some(text) = typed(&ev).filter(|t| !in_list && !in_field && !(on_button && t == " "))
        {
            return Some(self.search_past(b, os, tab, text));
        }
        self.run_chord(b, os, ev)
    }

    /// TEXT is typed in the search field of tab TAB, which gets the keys. In a narrow pane the field shows from now on.
    fn search_past(&mut self, b: &saman::Blocking, os: u64, tab: u64, text: String) -> Changed {
        let group = page::group(tab);
        if self.docs.documents().focus_field_now(os, &group) {
            return self.field_input(b, os, TextEv::Commit(text));
        }
        if let Some(v) = self.past.open.get_mut(&tab) {
            v.more = true;
            let field = v.core.words;
            let words = self.engine.peek(field) + &text;
            self.engine
                .write(tafl::Origin::User, |w| field.set(w, words));
        }
        self.docs.documents().focus_field(os, &group);
        self.all_dirty()
    }
}

/// The mode beside M; the first and the last one have none further.
fn beside(m: Mode, back: bool) -> Mode {
    let at = Mode::ALL.iter().position(|x| *x == m).unwrap_or(0);
    let to = if back { at.saturating_sub(1) } else { at + 1 };
    Mode::ALL.get(to).copied().unwrap_or(m)
}

macro_rules! history_command {
    ($id:literal, $title:literal, $doc:literal, $exposure:ident $(, $group:expr)?) => {
        bod::command! {
            id: $id,
            title: $title,
            doc: $doc,
            args: bod::ArgSpec::NONE,
            exposure: bod::Exposure::$exposure,
            $(group: $group,)?
            handler: |_cx, _args| Ok(json!({ "history": $id })),
        }
    };
}

history_command!(
    "history.open",
    "Open History",
    "Show the older changes of the file, or of the lines that are selected, in the place of its text. The same key again goes to the next older change.",
    Palette,
    bod::Group::at(bod::Menu::Edit, 1, 3).short("Show history")
);
history_command!(
    "history.open-project",
    "Open the History of the project",
    "Show the newest changes of all files of the project, also of deleted ones, in a tab of this window. The keys go to its search.",
    Palette,
    bod::Group::at(bod::Menu::View, 1, 9)
);
history_command!(
    "history.last-save",
    "Go back to the last save",
    "Give the text of the file as it was at its last save. It is one step: an undo takes it back.",
    Palette
);
history_command!(
    "history.act",
    "Do what the History offers",
    "Go back to before the selected change, take it out, or open its file. With a selection in the older text only those lines.",
    KeyOnly
);
history_command!(
    "history.back",
    "Close the last thing in the History",
    "End the question, empty the search, or close the History. The keys go back to the text.",
    KeyOnly
);
history_command!(
    "history.choose",
    "Choose a change",
    "Show the change that was clicked. A click on a row of the History runs it.",
    KeyOnly
);
history_command!(
    "history.older",
    "Older change",
    "Go to the next older row of the History.",
    KeyOnly
);
history_command!(
    "history.newer",
    "Newer change",
    "Go to the next newer row of the History.",
    KeyOnly
);
history_command!(
    "history.next-mark",
    "Next older mark",
    "Go to the next older save, commit or test run in the History.",
    KeyOnly
);
history_command!(
    "history.previous-mark",
    "Next newer mark",
    "Go to the next newer save, commit or test run in the History.",
    KeyOnly
);
history_command!(
    "history.next-place",
    "Next place that changes",
    "Go to the next place where the older text is different.",
    KeyOnly
);
history_command!(
    "history.previous-place",
    "Place before that changes",
    "Go to the place before where the older text is different.",
    KeyOnly
);
history_command!(
    "history.mode-go-back",
    "Go back in the History",
    "Show the text as it was before the selected change. Enter gives that text.",
    KeyOnly
);
history_command!(
    "history.mode-take-out",
    "Take a change out in the History",
    "Show the text without the selected change, and with all later ones. Enter gives that text.",
    KeyOnly
);
history_command!(
    "history.mode-compare",
    "Compare in the History",
    "Show what is different between the older text and the text now. Nothing changes.",
    KeyOnly
);
history_command!(
    "history.mode-next",
    "Next way to look at a change",
    "Choose the next one of Go back, Take out and Compare.",
    KeyOnly
);
history_command!(
    "history.mode-previous",
    "Way before to look at a change",
    "Choose the one before of Go back, Take out and Compare.",
    KeyOnly
);
history_command!(
    "history.scope-selection",
    "History of the selection",
    "Show only the changes of the selected lines.",
    KeyOnly
);
history_command!(
    "history.scope-file",
    "History of the file",
    "Show all changes of the file.",
    KeyOnly
);
history_command!(
    "history.scope-project",
    "History of the project",
    "Show the newest changes of all files of the project.",
    KeyOnly
);
history_command!(
    "history.leave-place",
    "Leave this place",
    "Keep the text of now at the place that waits for a choice.",
    KeyOnly
);
history_command!(
    "history.take-old",
    "Take the old text",
    "Take the text of before the change at the place that waits for a choice.",
    KeyOnly
);
history_command!(
    "history.more",
    "More of the History",
    "Show or hide the scope, the choice of what to do and the search in a narrow pane.",
    KeyOnly
);
history_command!(
    "history.forget-yes",
    "Delete the history now",
    "Say yes to the question before a history is deleted.",
    KeyOnly
);
history_command!(
    "history.forget-file",
    "Delete the history of this file",
    "Delete the older changes that drgnx kept of the file, after one question. The file and its unsaved text stay.",
    Palette
);
history_command!(
    "history.forget-project",
    "Delete the history of this project",
    "Delete the older changes that drgnx kept of all files of the project, after one question. The files and unsaved texts stay.",
    Palette
);
