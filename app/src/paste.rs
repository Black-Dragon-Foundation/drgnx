//! A paste (`edit.paste`, docs/develop/text-pane.md). The editor's own text goes in at once. Another program's is read on
//! a thread of its own, and what is typed goes on: the text goes in where the cursors were at the key, when it comes. The
//! status bar says that a paste waits. What ends the wait is an event: the text, the end of its program or of its offer, Esc,
//! an undo with nothing typed since, a reload of the file, or the end of the tab. A command that changes the text waits for the
//! pastes before it ([`crate::held`]).

use std::any::Any;
use std::sync::mpsc;

use mynd::view::ViewModel;
use mynd::{Obj, PastePlace};
use skra::DocId;
use std::path::Path;
use tidindi::{DedupTag, Level, Notice};

use crate::frame::{App, Changed};
use crate::link::Msg;

/// Reads the text that another program gives, on a thread that may wait.
pub type ReadText = Box<dyn FnOnce(&saman::Blocking) -> villa::Result<String> + Send>;

/// The text of the clipboard ([`crate::turn::Desktop::paste`]).
pub enum Pasted {
    Now(String),
    /// Another program was asked for it.
    Later {
        read: ReadText,
        /// READ ends when this is dropped.
        stop: Box<dyn Any>,
    },
}

/// A paste whose text has not come.
struct Waiting {
    number: u64,
    os: u64,
    place: PastePlace,
    got: mpsc::Receiver<villa::Result<String>>,
    _stop: Box<dyn Any>,
}

/// The pastes that wait for their text, in the order of their keys.
#[derive(Default)]
pub(crate) struct Pastes {
    waiting: Vec<Waiting>,
    last: u64,
}

impl Pastes {
    /// The places of the pastes that wait, which a text that comes in moves.
    pub(crate) fn places(&mut self) -> Vec<&mut PastePlace> {
        self.waiting.iter_mut().map(|w| &mut w.place).collect()
    }
}

impl App {
    /// GOT from the clipboard goes in at the cursors of view VIEW in window OS, as one step, or its place waits for it; a
    /// clipboard with no text changes nothing.
    pub(crate) fn paste_from(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        view: Obj<ViewModel>,
        got: villa::Result<Option<Pasted>>,
    ) -> Changed {
        let done = got.and_then(|got| match got {
            None => Ok(Changed::Nothing),
            Some(Pasted::Now(text)) if text.is_empty() => Ok(Changed::Nothing),
            Some(Pasted::Now(text)) => {
                let docs = self.docs.documents();
                let place = docs.paste_place(view)?;
                let mut later = self.later.places();
                docs.paste_at(b, &mut self.engine, &place, &text, &mut later)?;
                Ok(self.edited(os, view))
            }
            // the tab closes in this turn: nobody would see the text come
            Some(Pasted::Later { .. }) if self.later.closes(view) => Ok(Changed::Nothing),
            Some(Pasted::Later { read, stop }) => self.wait_for_text(os, view, read, stop),
        });
        self.held_go_on(view);
        done.unwrap_or_else(|e| self.command_failed("edit.paste", &e))
    }

    /// The text of READ goes in later where the cursors of view VIEW in window OS are now ([`Msg::Pasted`]).
    fn wait_for_text(
        &mut self,
        os: u64,
        view: Obj<ViewModel>,
        read: ReadText,
        stop: Box<dyn Any>,
    ) -> villa::Result<Changed> {
        let docs = self.docs.documents();
        // the ones whose tab is closed wait for nothing
        self.pastes.waiting.retain(|w| docs.paste_open(&w.place));
        let place = docs.paste_place(view)?;
        self.pastes.last += 1;
        let number = self.pastes.last;
        let (tx, got) = mpsc::channel();
        let post = self.post.clone();
        let started = saman::spawn_thread("app:paste", move |b| {
            // nobody takes it when the paste was given up
            if tx.send(read(b)).is_ok() {
                post.send(Msg::Pasted(number));
            }
        });
        // the thread ends with the text, or with STOP
        drop(started?);
        self.pastes.waiting.push(Waiting {
            number,
            os,
            place,
            got,
            _stop: stop,
        });
        self.keep_tab(os, view);
        self.sync_chrome();
        Ok(self.all_dirty())
    }

    /// The text of paste NUMBER came, or its program will not give it. The keys that waited for it go on.
    pub(crate) fn text_came(&mut self, b: &saman::Blocking, number: u64) -> Changed {
        let waiting = &mut self.pastes.waiting;
        let Some(i) = waiting.iter().position(|w| w.number == number) else {
            return Changed::Nothing;
        };
        let w = waiting.remove(i);
        let docs = self.docs.documents();
        if let Some(text) = w.got.try_recv().ok().filter(|_| docs.paste_open(&w.place)) {
            let went_in = text.and_then(|text| {
                if text.is_empty() {
                    return Ok(false);
                }
                let mut later: Vec<&mut PastePlace> =
                    waiting[i..].iter_mut().map(|w| &mut w.place).collect();
                later.extend(self.later.places());
                docs.paste_at(b, &mut self.engine, &w.place, &text, &mut later)
            });
            match went_in {
                Ok(true) => {
                    self.edited(w.os, w.place.view());
                }
                Ok(false) => {}
                Err(e) => {
                    self.command_failed("edit.paste", &e);
                }
            }
        }
        self.run_held(b);
        // the status bar said that it waits
        self.sync_chrome();
        self.all_dirty()
    }

    /// An undo in view VIEW gives up the newest paste there that waits, when nothing changed the text since its key.
    pub(crate) fn give_up_paste(&mut self, view: Obj<ViewModel>) -> bool {
        let waiting = &mut self.pastes.waiting;
        let Some(i) = waiting.iter().rposition(|w| w.place.view() == view) else {
            return false;
        };
        let gives_up = self.docs.documents().paste_unchanged(&waiting[i].place);
        if gives_up {
            drop(waiting.remove(i));
        }
        gives_up
    }

    /// Whether a paste in the document DOC waits for its text.
    pub(crate) fn paste_waits(&self, doc: DocId) -> bool {
        let docs = self.docs.docs();
        let mut waiting = self.pastes.waiting.iter();
        waiting.any(|w| w.place.doc() == doc && docs.paste_open(&w.place))
    }

    /// The pastes in the document DOC that wait are given up; whether there was one.
    pub(crate) fn give_up_pastes(&mut self, doc: DocId) -> bool {
        let waited = self.paste_waits(doc);
        self.pastes.waiting.retain(|w| w.place.doc() != doc);
        waited
    }

    /// The file PATH, whose text is the document DOC, was read again: a paste that waits has no place in the new text.
    pub(crate) fn pastes_lost(&mut self, path: &Path, doc: DocId) {
        self.later.text_is_new(doc);
        if !self.give_up_pastes(doc) {
            return;
        }
        let name = path.file_name().unwrap_or(path.as_os_str());
        self.notices.post(Notice {
            source: "editor".into(),
            level: Level::Warning,
            title: "Paste did not run".to_owned(),
            text: format!(
                "{} changed on disk before the text came. Paste it again.",
                name.to_string_lossy()
            ),
            key: Some(DedupTag("command:edit.paste".to_owned())),
            ..Notice::default()
        });
    }
}
