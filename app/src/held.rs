//! The keys that wait for a paste (docs/develop/text-pane.md). The text of a paste can come after its key
//! ([`crate::paste`]). A character that is typed meanwhile goes in at once, but a command that changes the text, or saves it,
//! means the text with the paste in it: it waits, and every key of that document after it, so that they act in their order.
//! They go on when the last paste before them has its text or is given up. The mouse never waits: the cursors that a press
//! puts meanwhile are for the keys after it.

use std::collections::VecDeque;

use mynd::view::ViewModel;
use mynd::{Obj, PastePlace, TextEv};
use skra::DocId;
use smidja::TabId;

use crate::frame::{App, Changed};
use crate::turn::Desktop;

/// What waits.
enum What {
    Command(String),
    /// Typed text, or what an input method sends; COMPOSED: an input method made it.
    Text {
        text: TextEv,
        composed: bool,
    },
    /// The cursors that the mouse put after the last key.
    Cursors,
    /// The user closed the tab.
    Close(TabId),
}

struct Act {
    os: u64,
    view: Obj<ViewModel>,
    doc: DocId,
    what: What,
    /// Where its cursors are; none: where the act before it leaves them.
    at: Option<PastePlace>,
}

/// The keys that wait, in their order.
#[derive(Default)]
pub(crate) struct Held {
    acts: VecDeque<Act>,
    /// The views of the acts, each with the number of its cursors' places ([`mynd::Documents::cursors_placed`]) after the
    /// last key: another number says that the mouse put them somewhere.
    known: Vec<(Obj<ViewModel>, u64)>,
}

impl Held {
    /// The places of the acts, which a text that comes in moves.
    pub(crate) fn places(&mut self) -> Vec<&mut PastePlace> {
        self.acts.iter_mut().filter_map(|a| a.at.as_mut()).collect()
    }

    fn has(&self, doc: DocId) -> bool {
        self.acts.iter().any(|a| a.doc == doc)
    }

    /// Whether the tab of view VIEW closes when its keys are done.
    pub(crate) fn closes(&self, view: Obj<ViewModel>) -> bool {
        let closes = |a: &Act| a.view == view && matches!(a.what, What::Close(_));
        self.acts.iter().any(closes)
    }

    /// The document DOC has another text: its keys act where the cursors are in that one.
    pub(crate) fn text_is_new(&mut self, doc: DocId) {
        for a in self.acts.iter_mut().filter(|a| a.doc == doc) {
            a.at = None;
        }
    }

    /// The cursors of view VIEW are at the place number NUMBER after a key; whether they were there already.
    fn know(&mut self, view: Obj<ViewModel>, number: u64) -> bool {
        match self.known.iter_mut().find(|(v, _)| *v == view) {
            Some((_, known)) => std::mem::replace(known, number) == number,
            None => {
                self.known.push((view, number));
                false
            }
        }
    }
}

/// Whether the command ID copies, and leaves the text as it is.
pub(crate) fn is_copy(id: &str) -> bool {
    id == "edit.copy" || id == "edit.copy-append"
}

/// Whether the command ID acts on the text that a paste before it makes.
fn needs_the_text(id: &str) -> bool {
    let own = [
        "edit.paste",
        "edit.paste-indented",
        "edit.undo",
        "edit.redo",
    ];
    id == "file.save" || (id.starts_with("edit.") && !own.contains(&id) && !is_copy(id))
}

impl App {
    /// WHAT in view VIEW of window OS waits.
    fn put_off(&mut self, os: u64, view: Obj<ViewModel>, what: What) -> villa::Result<()> {
        let docs = self.docs.documents();
        let at = docs.paste_place(view)?;
        let first = !self.later.acts.iter().any(|a| a.view == view);
        let same = self.later.know(view, docs.cursors_placed(view));
        self.later.acts.push_back(Act {
            os,
            view,
            doc: at.doc(),
            what,
            at: (first || !same).then_some(at),
        });
        self.keep_tab(os, view);
        Ok(())
    }

    /// The command ID in view VIEW of window OS waits, or is about what waits: Esc gives the pastes up, and an undo takes
    /// back the last key that waits. None: it runs now.
    pub(crate) fn hold_command(
        &mut self,
        os: u64,
        view: Obj<ViewModel>,
        id: &str,
    ) -> villa::Result<Option<Changed>> {
        let doc = self.docs.docs().view_doc(view)?;
        if id == "cursor.single" && self.give_up_pastes(doc) {
            self.sync_chrome();
            return Ok(Some(self.all_dirty()));
        }
        let held = self.later.has(doc);
        if held && id == "edit.undo" {
            let key = |a: &Act| matches!(a.what, What::Command(_) | What::Text { .. });
            let last = self.later.acts.iter().rposition(|a| a.doc == doc && key(a));
            if let Some(i) = last {
                self.later.acts.remove(i);
            }
            return Ok(Some(Changed::Nothing));
        }
        if !held && !(needs_the_text(id) && self.paste_waits(doc)) {
            return Ok(None);
        }
        self.put_off(os, view, What::Command(id.to_owned()))?;
        Ok(Some(Changed::Nothing))
    }

    /// TEXT waits when a key before it does; else it is given back.
    pub(crate) fn hold_text(
        &mut self,
        os: u64,
        view: Obj<ViewModel>,
        text: TextEv,
        composed: bool,
    ) -> Option<TextEv> {
        let doc = self.docs.docs().view_doc(view);
        if !doc.is_ok_and(|doc| self.later.has(doc)) {
            return Some(text);
        }
        let what = What::Text { text, composed };
        if let Err(e) = self.put_off(os, view, what) {
            self.command_failed("edit.paste", &e);
        }
        None
    }

    /// Whether keys wait in window OS.
    pub(crate) fn holds_in(&self, os: u64) -> bool {
        self.later.acts.iter().any(|a| a.os == os)
    }

    /// The next act that waits for no paste.
    fn next_held(&self) -> Option<usize> {
        let free = |a: &Act| !self.paste_waits(a.doc);
        self.later.acts.iter().position(free)
    }

    /// Whether a key that waited can go on now.
    pub(crate) fn held_can_run(&self) -> bool {
        self.next_held().is_some()
    }

    /// The keys that wait for no paste any more are done, each where its cursors were. One that pastes stops them until the
    /// turn has asked the desktop.
    pub(crate) fn run_held(&mut self, b: &saman::Blocking) -> Changed {
        self.keep_cursors();
        let mut out = Changed::Nothing;
        while self.paste.is_none()
            && let Some(act) = self.next_held().and_then(|i| self.later.acts.remove(i))
        {
            let docs = self.docs.documents();
            if let Some(at) = &act.at {
                docs.put_at(&mut self.engine, at);
            }
            if self.run_act(b, act.os, act.view, act.what).redraws() {
                out = self.all_dirty();
            }
            let placed = self.docs.docs().cursors_placed(act.view);
            self.later.know(act.view, placed);
        }
        if self.later.acts.is_empty() {
            self.later.known.clear();
        }
        out
    }

    /// The cursors that the mouse put after the last key of a view come back when its keys are done.
    fn keep_cursors(&mut self) {
        let known = self.later.known.clone();
        for (view, number) in known {
            let docs = self.docs.docs();
            let act = self.later.acts.iter().rfind(|a| a.view == view);
            let Some(os) = act.map(|a| a.os) else {
                continue;
            };
            if docs.cursors_placed(view) == number || self.later.closes(view) {
                continue;
            }
            if let Err(e) = self.put_off(os, view, What::Cursors) {
                tracing::debug!("the view of a held key is closed: {e}");
            }
        }
    }

    fn run_act(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        view: Obj<ViewModel>,
        what: What,
    ) -> Changed {
        let docs = self.docs.documents();
        match what {
            What::Cursors => {
                self.sync_chrome();
                self.dirty(os)
            }
            What::Close(tab) => match self.close_now(os, tab) {
                Ok(()) => self.all_dirty(),
                Err(r) => {
                    tracing::debug!("the tab was not closed: {r}");
                    Changed::Nothing
                }
            },
            What::Text { text, composed } => {
                if let Some(said) = self.refuse_edit(view) {
                    return said;
                }
                self.text_in(b, os, view, text, composed)
            }
            What::Command(id) => {
                if crate::keys::ends_step(&id) {
                    docs.end_step(view);
                }
                let done = if id == "file.save" {
                    self.save_in(os, view)
                } else if id.starts_with("edit.") && !is_copy(&id) {
                    match self.refuse_edit(view) {
                        Some(said) => Ok(said),
                        None => self.edit_in(b, os, view, &id),
                    }
                } else {
                    self.cursor_in(os, view, &id)
                };
                done.unwrap_or_else(|e| self.command_failed(&id, &e))
            }
        }
    }

    /// A key of view VIEW that waited asked for a paste, which has its text or its place now: the keys after it start from
    /// where the cursors are, whatever the mouse does until the text comes.
    pub(crate) fn held_go_on(&mut self, view: Obj<ViewModel>) {
        let docs = self.docs.documents();
        self.later.know(view, docs.cursors_placed(view));
        let next = self.later.acts.iter_mut().find(|a| a.view == view);
        if let Some(act) = next
            && act.at.is_none()
        {
            act.at = docs.paste_place(view).ok();
        }
    }

    /// Whether tab TAB of window OS has keys that wait: it gives up the pastes that they wait for, and closes after them.
    pub(crate) fn closes_after_held(&mut self, os: u64, tab: TabId) -> bool {
        let Some(view) = self.view_cell(tab).and_then(|v| v.get()) else {
            return false;
        };
        let Some(doc) = self
            .later
            .acts
            .iter()
            .find(|a| a.view == view)
            .map(|a| a.doc)
        else {
            return false;
        };
        self.give_up_pastes(doc);
        if !self.later.closes(view) {
            self.later.acts.push_back(Act {
                os,
                view,
                doc,
                what: What::Close(tab),
                at: None,
            });
        }
        true
    }

    /// Window OS closes: the keys that wait there go in now, with no paste that has no text.
    pub(crate) fn finish_held(&mut self, b: &saman::Blocking, desk: &mut dyn Desktop, os: u64) {
        while self.holds_in(os) {
            let of_window = |a: &Act| (a.os == os).then_some(a.doc);
            let docs: Vec<DocId> = self.later.acts.iter().filter_map(of_window).collect();
            for doc in docs {
                self.give_up_pastes(doc);
            }
            self.run_held(b);
            if let Some(ask) = self.paste.take() {
                self.paste_newest(b, ask, desk);
            }
        }
    }
}
