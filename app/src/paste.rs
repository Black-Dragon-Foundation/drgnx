//! A paste (`edit.paste`, docs/develop/text-pane.md). The editor's own text goes in at once. Another program's is read on
//! a thread of its own, and what is typed goes on: the text goes in where the cursors were at the key, when it comes. The
//! status bar says that a paste waits. What ends the wait is an event: the text, the end of its program or of its offer, Esc,
//! an undo with nothing typed since, a reload of the file, or the end of the tab. A command that changes the text waits for the
//! pastes before it ([`crate::held`]). A kill that is newer than the clipboard goes in in its place
//! ([`crate::clipboard::copies`]).

use std::any::Any;
use std::path::Path;
use std::sync::{Arc, mpsc};

use mynd::view::ViewModel;
use mynd::{BlockId, Obj, PastePlace, Taken};
use skra::DocId;
use tidindi::{DedupTag, Level, Notice};

use crate::clipboard::copies::{Before, hash};
use crate::field_edit::{FIELD_MAX, one_line};
use crate::frame::{App, Changed};
use crate::link::Msg;
use crate::turn::Desktop;

/// Reads the text that another program gives, on a thread that may wait.
pub type ReadText = Box<dyn FnOnce(&saman::Blocking) -> villa::Result<String> + Send>;

/// What is on the clipboard ([`crate::turn::Desktop::paste`]).
pub struct Pasted {
    pub clip: Clip,
    /// Its program marked it as a secret: no program may keep it.
    pub secret: bool,
    /// This editor put it there.
    pub ours: bool,
}

/// The text of the clipboard.
pub enum Clip {
    Now(String),
    /// Another program was asked for it.
    Later {
        read: ReadText,
        /// READ ends when this is dropped.
        stop: Box<dyn Any>,
    },
}

/// What came for a paste.
enum Came {
    /// The text of another program (`secret`: it has the mark), and the kill that it is newer than.
    Text {
        text: String,
        secret: bool,
        older: Option<Arc<Taken>>,
    },
    /// The program still has the text that it had at the last kill: the kill is newer.
    Kill(Arc<Taken>),
}

type ReadCame = Box<dyn FnOnce(&saman::Blocking) -> villa::Result<Came> + Send>;

/// A paste that a key asked for: it goes in at the cursors of view VIEW in window OS; FIT: with the indent of its place.
#[derive(Clone, Copy)]
pub(crate) struct AskPaste {
    pub os: u64,
    pub view: Obj<ViewModel>,
    pub fit: bool,
}

/// A paste whose text has not come.
struct Waiting {
    number: u64,
    os: u64,
    place: PastePlace,
    fit: bool,
    got: mpsc::Receiver<villa::Result<Came>>,
    _stop: Box<dyn Any>,
}

/// The pastes that wait for their text, in the order of their keys.
#[derive(Default)]
pub(crate) struct Pastes {
    waiting: Vec<Waiting>,
    fields: Vec<FieldWait>,
    last: u64,
}

/// A paste that a key asked for in a field: it goes into FIELD of window OS while that field has the keys.
#[derive(Clone, Copy)]
pub(crate) struct AskField {
    pub os: u64,
    pub field: BlockId,
}

/// A paste into a field whose text has not come.
struct FieldWait {
    number: u64,
    ask: AskField,
    got: mpsc::Receiver<villa::Result<Came>>,
    _stop: Box<dyn Any>,
}

/// What READ gives, as a paste takes it: the last KILL goes in its place when the program still has the text that it had
/// at the kill.
fn newest_of(read: ReadText, secret: bool, kill: Option<(Arc<Taken>, Before)>) -> ReadCame {
    Box::new(move |b: &saman::Blocking| {
        let text = read(b)?;
        // the read of what was there at the kill ends in each case: with that text, or with its offer
        let before = kill.as_ref().and_then(|(_, before)| *before.wait());
        Ok(match kill {
            Some((kill, _)) if before == Some(hash(&text)) => Came::Kill(kill),
            kill => Came::Text {
                text,
                secret,
                older: kill.map(|k| k.0),
            },
        })
    })
}

impl Pastes {
    /// The places of the pastes that wait, which a text that comes in moves.
    pub(crate) fn places(&mut self) -> Vec<&mut PastePlace> {
        self.waiting.iter_mut().map(|w| &mut w.place).collect()
    }
}

impl App {
    /// GOT from the clipboard goes in where ASK says, as one step, or its place waits for it; a clipboard with no text
    /// changes nothing. When the last kill is newer than what the clipboard has, the kill goes in.
    pub(crate) fn paste_from(
        &mut self,
        b: &saman::Blocking,
        ask: AskPaste,
        got: villa::Result<Option<Pasted>>,
    ) -> Changed {
        let done = got.and_then(|got| self.paste_got(b, ask, got));
        self.held_go_on(ask.view);
        done.unwrap_or_else(|e| self.command_failed("edit.paste", &e))
    }

    fn paste_got(
        &mut self,
        b: &saman::Blocking,
        ask: AskPaste,
        got: Option<Pasted>,
    ) -> villa::Result<Changed> {
        let view = ask.view;
        let kill = self.copies.last_kill();
        let Some(Pasted { clip, secret, ours }) = got else {
            return match kill {
                Some((kill, _)) => self.put_kill(b, ask, &kill),
                None => Ok(Changed::Nothing),
            };
        };
        match clip {
            Clip::Now(text) => {
                let same = |before: &Before| before.get() == Some(&Some(hash(&text)));
                if let Some((kill, before)) = &kill
                    && (ours || same(before))
                {
                    return self.put_kill(b, ask, kill);
                }
                if text.is_empty() {
                    return Ok(Changed::Nothing);
                }
                if self.put_text(b, ask, (&text, None))? && !ours {
                    self.came_in(view, &text, secret, kill.as_ref().map(|k| &k.0));
                }
                Ok(self.edited(ask.os, view))
            }
            // the tab closes in this turn: nobody would see the text come
            Clip::Later { .. } if self.later.closes(view) => Ok(Changed::Nothing),
            Clip::Later { read, stop } => {
                self.wait_for_text(ask, newest_of(read, secret, kill), stop)
            }
        }
    }

    /// The text of KILL goes in where ASK says.
    pub(crate) fn paste_kill(
        &mut self,
        b: &saman::Blocking,
        ask: AskPaste,
        kill: &Taken,
    ) -> Changed {
        let done = self.put_kill(b, ask, kill);
        self.held_go_on(ask.view);
        done.unwrap_or_else(|e| self.command_failed("edit.paste", &e))
    }

    fn put_kill(
        &mut self,
        b: &saman::Blocking,
        ask: AskPaste,
        kill: &Taken,
    ) -> villa::Result<Changed> {
        self.put_text(b, ask, (&kill.text, kill.parts()))?;
        Ok(self.edited(ask.os, ask.view))
    }

    /// A text, with its parts when it is of several cursors, goes in where ASK says; whether it did.
    fn put_text(
        &mut self,
        b: &saman::Blocking,
        ask: AskPaste,
        (text, parts): (&str, Option<&[String]>),
    ) -> villa::Result<bool> {
        let docs = self.docs.documents();
        let place = docs.paste_place(ask.view)?;
        let fitted = ask.fit.then(|| docs.fitted(&place, text, parts)).flatten();
        let all = (text, fitted.as_deref().or(parts));
        let mut later = self.later.places();
        let went = docs.paste_parts(b, &mut self.engine, &place, all, &mut later)?;
        if went {
            self.note_paste(ask.os, ask.view, hash(text), None);
        }
        Ok(went)
    }

    /// What READ gives goes in later where the cursors are now in the view of ASK ([`Msg::Pasted`]).
    fn wait_for_text(
        &mut self,
        AskPaste { os, view, fit }: AskPaste,
        read: ReadCame,
        stop: Box<dyn Any>,
    ) -> villa::Result<Changed> {
        let docs = self.docs.documents();
        // the ones whose tab is closed wait for nothing
        self.pastes.waiting.retain(|w| docs.paste_open(&w.place));
        let place = docs.paste_place(view)?;
        self.pastes.last += 1;
        let number = self.pastes.last;
        let got = self.read_later(number, read)?;
        self.pastes.waiting.push(Waiting {
            number,
            os,
            place,
            fit,
            got,
            _stop: stop,
        });
        self.keep_tab(os, view);
        self.sync_chrome();
        Ok(self.all_dirty())
    }

    /// Read what another program has on a thread of its own; [`Msg::Pasted`] with NUMBER says that it came.
    fn read_later(
        &mut self,
        number: u64,
        read: ReadCame,
    ) -> villa::Result<mpsc::Receiver<villa::Result<Came>>> {
        let (tx, got) = mpsc::channel();
        let post = self.post.clone();
        let started = saman::spawn_thread("app:paste", move |b| {
            // nobody takes it when the paste was given up
            if tx.send(read(b)).is_ok() {
                post.send(Msg::Pasted(number));
            }
        });
        // the thread ends with the text, or with its stop
        drop(started?);
        Ok(got)
    }

    /// The paste that ASK says goes into its field: what a paste into a file would take, as one line. Another program's
    /// text is read on a thread of its own, and what is typed goes on.
    pub(crate) fn paste_into_field(
        &mut self,
        b: &saman::Blocking,
        ask: AskField,
        desk: &mut dyn Desktop,
    ) -> Changed {
        let done = match self.own_newest() {
            Some(taken) => Ok(self.field_text(b, ask, &taken.text)),
            None => desk.paste().and_then(|got| self.field_got(b, ask, got)),
        };
        done.unwrap_or_else(|e| self.command_failed("edit.paste", &e))
    }

    fn field_got(
        &mut self,
        b: &saman::Blocking,
        ask: AskField,
        got: Option<Pasted>,
    ) -> villa::Result<Changed> {
        let kill = self.copies.last_kill();
        let Some(Pasted { clip, secret, ours }) = got else {
            return Ok(match kill {
                Some((kill, _)) => self.field_text(b, ask, &kill.text),
                None => Changed::Nothing,
            });
        };
        match clip {
            Clip::Now(text) => {
                let same = |before: &Before| before.get() == Some(&Some(hash(&text)));
                if let Some((kill, before)) = &kill
                    && (ours || same(before))
                {
                    return Ok(self.field_text(b, ask, &kill.text));
                }
                if !ours && !text.is_empty() {
                    let secret = secret || self.private_field(ask.os);
                    self.came_into_field(&text, secret, kill.as_ref().map(|k| &k.0));
                }
                Ok(self.field_text(b, ask, &text))
            }
            Clip::Later { read, stop } => {
                self.pastes.last += 1;
                let number = self.pastes.last;
                let got = self.read_later(number, newest_of(read, secret, kill))?;
                // one wait for each field: a second key asks again and takes the first one's place
                self.pastes.fields.retain(|w| w.ask.field != ask.field);
                self.pastes.fields.push(FieldWait {
                    number,
                    ask,
                    got,
                    _stop: stop,
                });
                Ok(Changed::Nothing)
            }
        }
    }

    /// TEXT goes into the field of ASK as one line, at the cursor or over the selection.
    fn field_text(&mut self, b: &saman::Blocking, ask: AskField, text: &str) -> Changed {
        if self.keys_field(ask.os) != Some(ask.field) {
            return Changed::Nothing;
        }
        let docs = self.docs.docs();
        let chars = |v: Option<String>| v.map_or(0, |v| v.chars().count());
        let has = chars(docs.field_value(&self.engine, ask.field))
            .saturating_sub(chars(docs.field_selection(&self.engine, ask.field)));
        let (line, cut) = one_line(text, FIELD_MAX.saturating_sub(has));
        if cut {
            self.notices.post(Notice {
                source: "editor".into(),
                level: Level::Warning,
                title: "Not all of the text was pasted".to_owned(),
                text: format!(
                    "A field takes {FIELD_MAX} characters by a paste. The rest was left out."
                ),
                key: Some(DedupTag("field:cut".to_owned())),
                ..Notice::default()
            });
        }
        if line.is_empty() {
            return self.all_dirty();
        }
        self.hush(ask.os);
        // the field gets it as it gets a typed text, also the field of a list that has the keys
        self.field_input(b, ask.os, mynd::TextEv::Commit(line))
    }

    /// The text of paste NUMBER into a field came; it goes in only while that field still has the keys.
    fn field_came(&mut self, b: &saman::Blocking, number: u64) -> Changed {
        let Some(i) = self.pastes.fields.iter().position(|w| w.number == number) else {
            return Changed::Nothing;
        };
        let w = self.pastes.fields.remove(i);
        let Ok(came) = w.got.try_recv() else {
            return Changed::Nothing;
        };
        if self.keys_field(w.ask.os) != Some(w.ask.field) {
            return Changed::Nothing;
        }
        match came {
            Ok(Came::Kill(kill)) => self.field_text(b, w.ask, &kill.text),
            Ok(Came::Text {
                text,
                secret,
                older,
            }) => {
                if !text.is_empty() {
                    let secret = secret || self.private_field(w.ask.os);
                    self.came_into_field(&text, secret, older.as_ref());
                }
                self.field_text(b, w.ask, &text)
            }
            Err(e) => self.command_failed("edit.paste", &e),
        }
    }

    /// The text of paste NUMBER came, or its program will not give it. The keys that waited for it go on.
    pub(crate) fn text_came(&mut self, b: &saman::Blocking, number: u64) -> Changed {
        let waiting = &mut self.pastes.waiting;
        let Some(i) = waiting.iter().position(|w| w.number == number) else {
            return self.field_came(b, number);
        };
        let w = waiting.remove(i);
        let docs = self.docs.documents();
        if let Some(came) = w.got.try_recv().ok().filter(|_| docs.paste_open(&w.place)) {
            let view = w.place.view();
            let went_in = came.and_then(|came| {
                let text = match &came {
                    Came::Text { text, .. } => (text.as_str(), None),
                    Came::Kill(kill) => (kill.text.as_str(), kill.parts()),
                };
                if text.0.is_empty() {
                    return Ok(None);
                }
                let mut later: Vec<&mut PastePlace> =
                    waiting[i..].iter_mut().map(|w| &mut w.place).collect();
                later.extend(self.later.places());
                let same = hash(text.0);
                let fitted = w.fit.then(|| docs.fitted(&w.place, text.0, text.1));
                let fitted = fitted.flatten();
                let text = (text.0, fitted.as_deref().or(text.1));
                let done = docs.paste_parts(b, &mut self.engine, &w.place, text, &mut later)?;
                Ok(done.then_some((came, same)))
            });
            match went_in {
                Ok(Some((came, same))) => {
                    if let Came::Text {
                        text,
                        secret,
                        older,
                    } = came
                    {
                        self.came_in(view, &text, secret, older.as_ref());
                    }
                    self.note_paste(w.os, view, same, None);
                    self.edited(w.os, view);
                }
                Ok(None) => {}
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
