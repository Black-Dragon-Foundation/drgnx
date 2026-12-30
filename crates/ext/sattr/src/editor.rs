//! The editor's side of the API: the generated `Api` implemented once, on the standards' crates. Both hosts call it,
//! and it decides on the [`Caller`] of each call:
//!
//! - commands: an extension's commands live in `bod::Registry` as `ext/<extension>/<id>`; an extension runs only
//!   commands exposed to extensions, and the origin that started the chain stays;
//! - keys: an extension binds no reserved key, shadows no prefix, and binds only its own commands or ones exposed to
//!   extensions;
//! - settings: an extension sets the scoped levels only, through `skipan::Settings::set_by_extension`, and is told the
//!   level of a value, never the file it came from;
//! - ask: a question has a timeout of at most five minutes, is never waited for, and its answer, or its failure, is
//!   delivered later;
//! - notices: keys and ids belong to the extension that posted them, and each extension may hold only a few.

use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use serde_json::Value;

use crate::generated::drgnx_api_v0_2_0 as api;
use crate::ports::{AgentAct, Change, Documents, Facts, Rights, Table};
use crate::rights::Through;
use crate::{Asked, Caller, Ends, Place, Stop};
use api::commands::{ArgKind, ArgSpec, CommandSpec, Exposure};
use api::entry::AnsweredHow;
use api::types::{Error, ErrorKind};
use mal::rights::{Projects, Right};

/// The longest an extension's question waits for the user.
pub const MAX_QUESTION_MS: u32 = 300_000;
/// How many notices and unanswered questions one extension may hold at once.
pub const MAX_PER_EXTENSION: usize = 20;

struct Pending {
    extension: String,
    /// The call that asked, whole.
    asked: Asked,
    id: u64,
    task: saman::Task<spurn::Answer>,
}

/// An answer to deliver to the extension that asked (through its `answered`).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Delivery {
    pub extension: String,
    pub question: u64,
    pub choice: String,
    pub how: AnsweredHow,
    /// The call that asked, whole; its place is none when it is gone.
    pub asked: Asked,
}

/// An extension's command that something ran: the host calls the extension's `run` with `id`.
#[derive(Clone, PartialEq, Debug)]
pub struct Invocation {
    pub extension: String,
    pub id: String,
    pub args: Value,
    /// Who ran it, through which extensions, and from where.
    pub asked: Asked,
}

/// The action of a key-clash notice.
pub const REBIND_ACTION: &str = "bind-another-key";

/// What asks the user for a chord (the UI's prompt): the command it is for; none when they decline.
pub trait ChordPrompt {
    fn chord(&self, command: &str) -> Option<String>;
}

/// What the UI reads of the editor. It takes no lock of the [`Editor`], so a slow extension holds nothing that the UI
/// reads.
#[derive(Clone, Default)]
pub struct UiReads {
    commands: Arc<Table<bod::Registry>>,
    keys: Arc<Table<lykill::Keymap>>,
}

impl UiReads {
    /// The command registry as it is now.
    pub fn commands(&self) -> Arc<bod::Registry> {
        self.commands.now()
    }

    /// The key map as it is now.
    pub fn keys(&self) -> Arc<lykill::Keymap> {
        self.keys.now()
    }
}

pub struct Editor {
    /// Shared: a caller that reads or reloads files takes its own handle and leaves the editor's lock first.
    pub settings: Arc<skipan::Settings>,
    pub notices: tidindi::Notices,
    ask: spurn::Ask,
    questions: Vec<Pending>,
    pub next_question: u64,
    owners: BTreeMap<u64, String>,
    /// The notices that offer to rebind a wanted binding: the notice, its extension's command and the chord it asked for.
    rebinds: BTreeMap<u64, (String, Vec<lykill::KeyEvent>)>,
    invocations: Arc<Mutex<Vec<Invocation>>>,
    /// The editor's documents and views, held by their owner: the API calls through it and keeps no list of its own.
    documents: Option<Arc<dyn Documents>>,
    /// The command registry and the key map: the one store of each, which the UI reads too.
    reads: UiReads,
    /// The writer the hub's registry gave each extension.
    extension_writers: BTreeMap<String, skra::WriterId>,
    /// The `ui` interface's types, handles and queued patches.
    ui: UiState,
    /// What the editor says of documents and places.
    pub(crate) facts: Option<Arc<dyn Facts>>,
    /// The rights of each extension's version.
    pub(crate) rights: BTreeMap<String, Arc<dyn Rights>>,
    /// Whether each extension is off: the flag that its host holds too.
    stops: BTreeMap<String, Stop>,
}

impl Ends for Editor {
    fn stop_of(&mut self, extension: &str) -> Stop {
        self.stop_flag_of(extension)
    }

    fn end(&mut self, extension: &str) {
        self.stop_extension(extension);
    }
}

/// The most rows one `views.projection` call reads.
pub const MAX_READ_ROWS: u32 = 10_000;
/// The most bytes of text that one call reads or inserts; a larger text is read in parts.
pub const MAX_READ_BYTES: usize = 1 << 20;

pub(crate) fn err(kind: ErrorKind, message: &str) -> Error {
    Error {
        kind,
        message: message.to_string(),
    }
}

pub(crate) fn kind(k: villa::Kind) -> ErrorKind {
    match k {
        villa::Kind::NotFound => ErrorKind::NotFound,
        villa::Kind::Conflict => ErrorKind::Conflict,
        villa::Kind::Unavailable | villa::Kind::Io | villa::Kind::Timeout => ErrorKind::Unavailable,
        villa::Kind::Refused => ErrorKind::Refused,
        villa::Kind::Invalid => ErrorKind::Invalid,
        villa::Kind::Cancelled => ErrorKind::Cancelled,
        _ => ErrorKind::Internal,
    }
}

/// A villa error as the API's: its kind, and the sentence the user would read (never its detail).
fn fail(e: villa::Error) -> Error {
    Error {
        kind: kind(e.kind()),
        message: e.message().to_string(),
    }
}

fn exposure_of(e: Exposure) -> bod::Exposure {
    match e {
        Exposure::Palette => bod::Exposure::Palette,
        Exposure::Agent => bod::Exposure::Agent,
        Exposure::Extension => bod::Exposure::Extension,
        Exposure::KeyOnly => bod::Exposure::KeyOnly,
    }
}

fn exposure_to(e: bod::Exposure) -> Exposure {
    match e {
        bod::Exposure::Palette => Exposure::Palette,
        bod::Exposure::Agent => Exposure::Agent,
        bod::Exposure::Extension => Exposure::Extension,
        bod::Exposure::KeyOnly => Exposure::KeyOnly,
    }
}

fn kind_of(k: ArgKind) -> bod::ArgKind {
    match k {
        ArgKind::String => bod::ArgKind::String,
        ArgKind::Number => bod::ArgKind::Number,
        ArgKind::Bool => bod::ArgKind::Bool,
        ArgKind::Path => bod::ArgKind::Path,
        ArgKind::Choice => bod::ArgKind::Choice,
    }
}

fn kind_to(k: bod::ArgKind) -> ArgKind {
    match k {
        bod::ArgKind::String => ArgKind::String,
        bod::ArgKind::Number => ArgKind::Number,
        bod::ArgKind::Bool => ArgKind::Bool,
        bod::ArgKind::Path => ArgKind::Path,
        bod::ArgKind::Choice => ArgKind::Choice,
    }
}

/// The arguments as the WIT spells them, as the registry holds them.
fn parse_args(specs: &[ArgSpec]) -> Result<bod::ArgSpec, Error> {
    let mut args = Vec::new();
    for a in specs {
        if a.name.trim().is_empty() {
            return Err(err(ErrorKind::Invalid, "An argument needs a name."));
        }
        args.push(bod::Arg {
            name: a.name.clone(),
            kind: kind_of(a.kind),
            required: a.required,
            doc: a.doc.clone(),
        });
    }
    Ok(bod::ArgSpec { args })
}

impl Editor {
    /// An editor whose questions are asked on EXECUTOR, answered by PRESENTER (none: a headless run, which answers every
    /// question's default at once).
    pub fn new(
        executor: Arc<saman::Executor>,
        presenter: Option<Arc<dyn spurn::Presenter>>,
    ) -> Editor {
        let ask = match presenter {
            Some(p) => spurn::Ask::interactive(executor, p),
            None => spurn::Ask::headless(executor),
        };
        Editor {
            settings: Arc::new(skipan::Settings::new()),
            notices: tidindi::Notices::new(),
            ask,
            questions: Vec::new(),
            next_question: 0,
            owners: BTreeMap::new(),
            rebinds: BTreeMap::new(),
            invocations: Arc::new(Mutex::new(Vec::new())),
            documents: None,
            reads: UiReads::default(),
            extension_writers: BTreeMap::new(),
            ui: UiState::default(),
            facts: None,
            rights: BTreeMap::new(),
            stops: BTreeMap::new(),
        }
    }

    /// Gives the API what the editor says of documents and places.
    pub fn set_facts(&mut self, facts: Arc<dyn Facts>) {
        self.facts = Some(facts);
    }

    /// Gives EXTENSION the rights of the version that runs. Without them it has none.
    pub fn set_rights(&mut self, extension: &str, rights: Arc<dyn Rights>) {
        self.rights.insert(extension.to_string(), rights);
    }

    /// Gives the API the editor's documents and views (their owner). Until then every `buffers` and `views` call is
    /// `unavailable`.
    pub fn set_documents(&mut self, documents: Arc<dyn Documents>) {
        self.documents = Some(documents);
    }

    /// The command registry as it is now.
    pub fn registry(&self) -> Arc<bod::Registry> {
        self.reads.commands()
    }

    /// Changes the command registry.
    pub fn change_registry<R>(&self, f: impl FnOnce(&mut bod::Registry) -> R) -> R {
        self.reads.commands.change(f)
    }

    /// The key map as it is now.
    pub fn keys(&self) -> Arc<lykill::Keymap> {
        self.reads.keys()
    }

    /// Changes the key map.
    pub fn change_keys<R>(&self, f: impl FnOnce(&mut lykill::Keymap) -> R) -> R {
        self.reads.keys.change(f)
    }

    /// The handle that the UI reads commands and keys from.
    pub fn ui_reads(&self) -> UiReads {
        self.reads.clone()
    }

    /// Ends EXTENSION at once: its flag is set (a running call ends, each call into the API is refused), and its
    /// commands, keys, questions, queued runs, notices, model types and handles go. A second stop finds nothing.
    pub fn stop_extension(&mut self, extension: &str) {
        self.stop_flag_of(extension).stop();
        let commands = format!("ext/{extension}/");
        self.change_registry(|r| r.remove_prefix(&commands));
        self.change_keys(|k| k.unload_extension(extension));
        // a dropped question's task is cancelled
        self.questions.retain(|p| p.extension != extension);
        saman::lock(&self.invocations).retain(|i| i.extension != extension);
        let mut notices: Vec<u64> = self
            .owners
            .iter()
            .filter(|(_, owner)| *owner == extension)
            .map(|(id, _)| *id)
            .collect();
        self.owners.retain(|_, owner| owner != extension);
        // the offers to bind a key that it wanted
        notices.extend(
            self.rebinds
                .iter()
                .filter(|(_, (command, _))| command.starts_with(&commands))
                .map(|(id, _)| *id),
        );
        self.rebinds
            .retain(|_, (command, _)| !command.starts_with(&commands));
        for id in notices {
            // the only failure is that the notice is gone already, which is what is wanted
            drop(self.notices.dismiss(tidindi::NoticeId(id)));
        }
        let types = format!("{extension}.");
        self.ui.types.retain(|name, _| !name.starts_with(&types));
        let held: Vec<u64> = self
            .ui
            .held
            .iter()
            .filter(|(_, h)| h.extension == extension)
            .map(|(rep, _)| *rep)
            .collect();
        for rep in held {
            self.drop_model(rep);
        }
        self.ui.queued.retain(|(owner, _, _)| owner != extension);
        self.ui.panes.retain(|_, owner| owner != extension);
    }

    /// Turns EXTENSION on again, for the host that loads it anew: a new flag, so a host of before stays off.
    pub fn start_extension(&mut self, extension: &str) {
        if self.stops.get(extension).is_some_and(Stop::stopped) {
            self.stops.remove(extension);
        }
    }

    fn stop_flag_of(&mut self, extension: &str) -> Stop {
        self.stops.entry(extension.to_string()).or_default().clone()
    }

    /// An extension that is off does nothing through the API.
    fn on(&self, caller: &Caller) -> Result<(), Error> {
        if self.stops.get(&caller.extension).is_some_and(Stop::stopped) {
            return Err(err(ErrorKind::Refused, "The extension is turned off."));
        }
        Ok(())
    }

    fn drop_model(&mut self, rep: u64) {
        if let Some(Held { made: Ok(id), .. }) = self.ui.held.remove(&rep)
            && let Some(s) = self.ui.surface.as_deref_mut()
        {
            s.forget(id);
        }
    }

    /// The writer of EXTENSION's edits: the one the hub's writer registry gave it (`assign_extension_writer`); none
    /// until then. The editor makes no id of its own.
    pub fn extension_writer(&self, extension: &str) -> Option<skra::WriterId> {
        self.extension_writers.get(extension).copied()
    }

    /// Tells the editor which writer EXTENSION is, from the hub's registry (`WriterKind::Extension`), when the extension
    /// loads.
    pub fn assign_extension_writer(&mut self, extension: &str, writer: skra::WriterId) {
        self.extension_writers.insert(extension.to_string(), writer);
    }

    /// The name a writer of a document is shown under to extensions: `ext/<name>` for an extension, else its id.
    fn writer_name(&self, w: skra::WriterId) -> String {
        match self.extension_writers.iter().find(|(_, id)| **id == w) {
            Some((name, _)) => format!("ext/{name}"),
            None => w.0.iter().map(|b| format!("{b:02x}")).collect(),
        }
    }

    fn documents(&self) -> Result<Arc<dyn Documents>, Error> {
        self.documents.clone().ok_or_else(|| {
            err(
                ErrorKind::Unavailable,
                "The editor has no documents open yet.",
            )
        })
    }

    /// Lay a key profile over the keymap (the user's, a later one). An extension's binding that would now shadow a
    /// prefix is dropped, and the user is told in a notice that offers another key.
    pub fn layer_profile(&mut self, profile: &lykill::Profile) {
        for d in self.change_keys(|k| k.layer(profile)) {
            let body = format!(
                "The extension `{}` bound `{}`, which is the start of a chord in the profile `{}`.",
                d.extension, d.command, profile.name
            );
            self.offer_rebind(
                "A key binding was dropped",
                &d.extension,
                &d.command,
                d.chord,
                body,
            );
        }
    }

    /// A notice about a binding an extension wanted and did not get, with the action that lets the user choose another key.
    fn offer_rebind(
        &mut self,
        title: &str,
        extension: &str,
        command: &str,
        chord: Vec<lykill::KeyEvent>,
        body: String,
    ) {
        let id = self.notices.post(tidindi::Notice {
            level: tidindi::Level::Warning,
            title: title.to_string(),
            text: body,
            actions: vec![tidindi::Action {
                id: REBIND_ACTION.to_string(),
                label: "Bind to another key…".to_string(),
            }],
            key: Some(tidindi::DedupTag(format!(
                "key-clash:{extension}:{command}:{chord:?}"
            ))),
            ..tidindi::Notice::default()
        });
        self.rebinds.insert(id.0, (command.to_string(), chord));
    }

    /// The user invoked an action of a notice. `bind-another-key` asks CHORDS for a chord (a prompt is allowed: the user
    /// asked for it) and writes the choice to the user's own level, never to the extension. The notice goes when it is done.
    ///
    /// It takes the editor's lock only for short steps: the prompt and the write of the user's keys file run with no
    /// lock held, and one turn of the keymap's `user_turn` holds the change and its write, so two decisions reach the
    /// file in order. When the write fails, the choice stays in force and the notice stays.
    pub fn run_notice_action(
        editor: &Mutex<Editor>,
        b: &saman::Blocking,
        notice: tidindi::NoticeId,
        action: &str,
        chords: &dyn ChordPrompt,
    ) -> villa::Result<()> {
        if action != REBIND_ACTION {
            return Err(villa::Error::not_found("The notice has no such action."));
        }
        let no_rebinding = || villa::Error::not_found("The notice offers no rebinding.");
        let (command, turn) = {
            let ed = saman::lock(editor);
            let (command, _) = ed.rebinds.get(&notice.0).ok_or_else(no_rebinding)?;
            (command.clone(), ed.keys().user_turn())
        };
        let Some(to) = chords.chord(&command) else {
            return Ok(());
        };
        let _turn = turn.enter(b);
        let write = {
            let ed = saman::lock(editor);
            // read again in the turn: another action may have ended this notice while the user chose
            let (command, from) = ed
                .rebinds
                .get(&notice.0)
                .cloned()
                .ok_or_else(no_rebinding)?;
            ed.change_keys(|k| k.rebind_by_user(&command, &from, &to))?
        };
        write.write(b)?;
        let mut ed = saman::lock(editor);
        ed.rebinds.remove(&notice.0);
        ed.notices.dismiss(notice)
    }

    /// The commands of extensions that were run, for the host to hand to each extension's `run`.
    pub fn take_invocations(&mut self) -> Vec<Invocation> {
        std::mem::take(&mut *saman::lock(&self.invocations))
    }

    /// The answers that have come in, and the questions that failed, to deliver to the extensions that asked: an
    /// extension always hears back. It never waits (the host polls it each turn of its loop).
    pub fn poll_answers(&mut self) -> Vec<Delivery> {
        self.poll_answers_with(&mut Context::from_waker(Waker::noop()))
    }

    /// [`Self::poll_answers`] with CX's waker registered on every question still open, so a caller that awaits
    /// (`std::future::poll_fn`) is woken when one is answered or fails, instead of polling in a loop.
    pub fn poll_answers_with(&mut self, cx: &mut Context<'_>) -> Vec<Delivery> {
        let mut out = Vec::new();
        let facts = self.facts.clone();
        self.questions
            .retain_mut(|p| match Pin::new(&mut p.task).poll(cx) {
                Poll::Pending => true,
                Poll::Ready(r) => {
                    let (mut choice, mut how) = match r {
                        Ok(a) => (
                            a.choice,
                            match a.by {
                                spurn::AnswerBy::User => AnsweredHow::User,
                                spurn::AnswerBy::Default => AnsweredHow::Default,
                                spurn::AnswerBy::Timeout => AnsweredHow::Timeout,
                            },
                        ),
                        Err(_) => (String::new(), AnsweredHow::Cancelled),
                    };
                    let mut asked = p.asked.clone();
                    // the tile of the call is gone: the answer has nowhere to go
                    let gone = asked.place.as_ref().is_some_and(|place| {
                        facts
                            .as_ref()
                            .is_some_and(|f| f.window_of(place.tile).is_none())
                    });
                    if gone {
                        asked.place = None;
                        choice = String::new();
                        how = AnsweredHow::Cancelled;
                    }
                    out.push(Delivery {
                        extension: p.extension.clone(),
                        question: p.id,
                        choice,
                        how,
                        asked,
                    });
                    false
                }
            });
        out
    }

    fn live_notices(&mut self, extension: &str) -> usize {
        let notices = &self.notices;
        self.owners
            .retain(|id, _| notices.get(tidindi::NoticeId(*id)).is_some());
        self.owners.values().filter(|e| *e == extension).count()
    }
}

impl api::types::Api for Editor {}
impl Editor {
    /// The place of the call CALL, which must be the one that runs.
    fn place_of<'a>(&self, caller: &'a Caller, call: u64) -> Result<Option<&'a Place>, Error> {
        self.on(caller)?;
        if call != caller.call {
            return Err(err(ErrorKind::NotFound, "That call is over."));
        }
        Ok(caller.place.as_ref())
    }

    /// The window that the tile of PLACE is in now; none: the tile is gone.
    fn window_now(&self, place: &Place) -> Option<u64> {
        match &self.facts {
            Some(f) => f.window_of(place.tile),
            None => Some(place.window),
        }
    }
}

impl api::places::Api for Editor {
    fn window(&mut self, caller: &Caller, call: u64) -> Result<u64, Error> {
        let place = self.place_of(caller, call)?;
        Ok(place.and_then(|p| self.window_now(p)).unwrap_or(0))
    }

    fn tile(&mut self, caller: &Caller, call: u64) -> Result<u64, Error> {
        let place = self.place_of(caller, call)?;
        Ok(place
            .filter(|p| self.window_now(p).is_some())
            .map_or(0, |p| p.tile))
    }

    fn view(&mut self, caller: &Caller, call: u64) -> Result<u64, Error> {
        let place = self.place_of(caller, call)?;
        Ok(place
            .filter(|p| self.window_now(p).is_some())
            .map_or(0, |p| p.view))
    }

    fn document(&mut self, caller: &Caller, call: u64) -> Result<u64, Error> {
        let place = self.place_of(caller, call)?;
        Ok(place.map_or(0, |p| p.document))
    }

    fn project(&mut self, caller: &Caller, call: u64) -> Result<u64, Error> {
        let place = self.place_of(caller, call)?;
        Ok(place
            .and_then(|p| p.project.as_ref())
            .map_or(0, |p| p.number))
    }

    fn asked_by(&mut self, caller: &Caller, call: u64) -> Result<api::types::Asker, Error> {
        self.place_of(caller, call)?;
        Ok(match &caller.origin {
            bod::Origin::User => api::types::Asker::User(String::new()),
            bod::Origin::Agent(a) => api::types::Asker::Agent(a.clone()),
            bod::Origin::Extension(e) => api::types::Asker::Extension(e.clone()),
        })
    }

    fn via(&mut self, caller: &Caller, call: u64) -> Result<Vec<String>, Error> {
        self.place_of(caller, call)?;
        Ok(caller.via.clone())
    }
}

impl api::buffers::Api for Editor {
    fn open(&mut self, caller: &Caller) -> Result<Vec<u64>, Error> {
        self.on(caller)?;
        self.readable(caller)
    }

    fn text(
        &mut self,
        caller: &Caller,
        doc: u64,
        start: u64,
        end: u64,
        version: u64,
    ) -> Result<api::buffers::Part, Error> {
        self.on(caller)?;
        let documents = self.documents()?;
        self.may_read(caller, doc, Through::Number)?;
        if start > end {
            return Err(err(
                ErrorKind::Invalid,
                "Read a range that ends after it starts.",
            ));
        }
        let snapshot = documents.snapshot(doc).map_err(fail)?;
        if version != 0 && version != snapshot.version() {
            return Err(err(ErrorKind::Conflict, "The document changed."));
        }
        let (next, text) = snapshot.read(index(start)?, index(end)?, MAX_READ_BYTES);
        Ok(api::buffers::Part {
            version: snapshot.version(),
            next: next as u64,
            text,
        })
    }

    fn edit(
        &mut self,
        caller: &Caller,
        doc: u64,
        version: u64,
        changes: Vec<api::buffers::Change>,
    ) -> Result<u64, Error> {
        self.on(caller)?;
        let documents = self.documents()?;
        let expect = self.may_change(caller, doc)?;
        let by = self
            .extension_writers
            .get(&caller.extension)
            .copied()
            .ok_or_else(|| {
                err(
                    ErrorKind::Unavailable,
                    "This extension has no writer from the hub yet.",
                )
            })?;
        // bounded like a read: a runaway extension cannot ask the editor for a text of any size
        let inserted: usize = changes.iter().map(|c| c.ins.len()).sum();
        if inserted > MAX_READ_BYTES {
            return Err(err(
                ErrorKind::Limit,
                "Insert at most 1048576 bytes in one edit.",
            ));
        }
        let mut all = Vec::with_capacity(changes.len());
        for c in changes {
            all.push(Change {
                at: index(c.at)?,
                del: index(c.del)?,
                ins: c.ins,
            });
        }
        let mut spans: Vec<(usize, usize)> = all.iter().map(|c| (c.at, c.del)).collect();
        spans.sort_unstable();
        if spans
            .windows(2)
            .any(|w| w[0].0.saturating_add(w[0].1) > w[1].0)
        {
            return Err(err(ErrorKind::Invalid, "The changes of one edit overlap."));
        }
        // the extension host's own thread, which no runtime owns: the edit's write takes the blocking token
        saman::entry(|b| documents.edit(b, doc, &expect, version, by, &all))
            .and_then(|r| r)
            .map_err(fail)
    }

    fn language(&mut self, caller: &Caller, doc: u64) -> Result<String, Error> {
        self.on(caller)?;
        let documents = self.documents()?;
        self.may_read(caller, doc, Through::Number)?;
        documents.language(doc).map_err(fail)
    }

    fn writers(&mut self, caller: &Caller, doc: u64) -> Result<Vec<String>, Error> {
        self.on(caller)?;
        let documents = self.documents()?;
        self.may_read(caller, doc, Through::Number)?;
        let ids = documents.writers(doc).map_err(fail)?;
        Ok(ids.into_iter().map(|w| self.writer_name(w)).collect())
    }
}

impl Editor {
    /// The call may read the document that VIEW shows now.
    fn may_view(&self, caller: &Caller, view: u64) -> Result<(), Error> {
        let doc = self
            .facts
            .as_ref()
            .and_then(|f| f.view_document(view))
            .ok_or_else(|| err(ErrorKind::NotFound, "There is no such view."))?;
        self.may_read(caller, doc, Through::View(view))?;
        Ok(())
    }
}

impl api::views::Api for Editor {
    fn cursors(&mut self, caller: &Caller, view: u64) -> Result<Vec<api::views::Range>, Error> {
        self.on(caller)?;
        let documents = self.documents()?;
        self.may_view(caller, view)?;
        let sels = documents.cursors(view).map_err(fail)?;
        Ok(sels
            .into_iter()
            .map(|(anchor, head)| api::views::Range {
                anchor: anchor as u64,
                head: head as u64,
            })
            .collect())
    }

    fn projection(
        &mut self,
        caller: &Caller,
        view: u64,
        start: u32,
        end: u32,
    ) -> Result<String, Error> {
        self.on(caller)?;
        if start > end || end - start > MAX_READ_ROWS {
            return Err(err(
                ErrorKind::Invalid,
                "Read rows that end after they start, at most 10000 of them.",
            ));
        }
        let documents = self.documents()?;
        self.may_view(caller, view)?;
        documents
            .projection(view, start as usize..end as usize, MAX_READ_BYTES)
            .map_err(fail)
    }
}

/// A position or a count of the API as an index.
fn index(n: u64) -> Result<usize, Error> {
    usize::try_from(n).map_err(|_| err(ErrorKind::Invalid, "This number is too large."))
}

impl api::commands::Api for Editor {
    fn register(&mut self, caller: &Caller, command: CommandSpec) -> Result<(), Error> {
        self.on(caller)?;
        crate::valid_extension_name(&caller.extension).map_err(fail)?;
        if command.id.trim().is_empty() {
            return Err(err(ErrorKind::Invalid, "A command needs an id."));
        }
        // the user decides, per extension, whether its commands are open to agents
        if matches!(command.exposure, Exposure::Agent)
            && self.holds(caller, Right::AgentsRun, None).is_err()
        {
            return Err(err(
                ErrorKind::Refused,
                "An extension's commands are open to agents only with the user's approval for that extension (the right `agents-run`).",
            ));
        }
        // an extension's ids are its own: `ext/vim/visit`, never `buffer.save`
        let full = format!("ext/{}/{}", caller.extension, command.id);
        let queue = Arc::clone(&self.invocations);
        let (extension, id) = (caller.extension.clone(), command.id.clone());
        let rights = self.rights.get(&caller.extension).cloned();
        let args = parse_args(&command.args)?;
        let exposure = exposure_of(command.exposure);
        let title = command.title;
        let doc = command.doc;
        let source = bod::SourceLoc {
            file: format!("extension {}", caller.extension),
            line: 0,
        };
        self.change_registry(|registry| {
            registry.register(
                bod::Command {
                    id: bod::CommandId(full),
                    title,
                    doc,
                    args,
                    source,
                    exposure,
                    needs: Some(Vec::new()),
                    group: None,
                },
                // the extension's code runs in its host: the command is queued for it
                bod::handler(move |cx, args| {
                    // the right may be taken away after the command was offered
                    // an agent's run names no project, so only a right for all projects covers it
                    let agents = || {
                        rights.as_ref().is_some_and(|r| {
                            r.now()
                                .granted
                                .iter()
                                .any(|g| g.right == Right::AgentsRun && g.projects == Projects::All)
                        })
                    };
                    if matches!(cx.origin, bod::Origin::Agent(_)) && !agents() {
                        return Err(villa::Error::refused(
                            "Agents may no longer run this extension's commands.",
                        ));
                    }
                    saman::lock(&queue).push(Invocation {
                        extension: extension.clone(),
                        id: id.clone(),
                        args,
                        asked: Asked {
                            via: cx.via.clone(),
                            ..Asked::from(cx.origin.clone())
                        },
                    });
                    Ok(Value::Null)
                }),
            )
        })
        .map_err(fail)
    }

    fn describe(&mut self, caller: &Caller, id: String) -> Result<CommandSpec, Error> {
        self.on(caller)?;
        let registry = self.registry();
        let c = visible(&registry, caller, &id)?;
        Ok(CommandSpec {
            id: c.id.0.clone(),
            title: c.title.clone(),
            doc: c.doc.clone(),
            args: c
                .args
                .args
                .iter()
                .map(|a| ArgSpec {
                    name: a.name.clone(),
                    kind: kind_to(a.kind),
                    required: a.required,
                    doc: a.doc.clone(),
                })
                .collect(),
            exposure: exposure_to(c.exposure),
        })
    }

    fn run(&mut self, caller: &Caller, id: String, args: String) -> Result<String, Error> {
        self.on(caller)?;
        let args: Value = if args.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&args)
                .map_err(|_| err(ErrorKind::Invalid, "The arguments are not JSON."))?
        };
        let registry = self.registry();
        self.may_run(caller, &registry, &id)?;
        // the origin that started the chain goes through, and the extensions that the call goes through
        let mut via = caller.via.clone();
        via.push(caller.extension.clone());
        let mut cx = bod::Cx {
            origin: caller.origin.clone(),
            via,
        };
        let queued = saman::lock(&self.invocations).len();
        let out = registry.run(&id, args, &mut cx).map_err(fail)?;
        // what the command queued for an extension starts from the place of this call
        for call in saman::lock(&self.invocations).iter_mut().skip(queued) {
            call.asked.place = caller.place.clone();
        }
        Ok(out.to_string())
    }

    fn find_source(&mut self, caller: &Caller, id: String) -> Result<String, Error> {
        self.on(caller)?;
        let registry = self.registry();
        let c = visible(&registry, caller, &id)?;
        Ok(format!("{}:{}", c.source.file, c.source.line))
    }
}

/// Whether the command C is the extension's own.
fn is_own(caller: &Caller, id: &str) -> bool {
    id.strip_prefix("ext/")
        .and_then(|rest| rest.strip_prefix(caller.extension.as_str()))
        .is_some_and(|rest| rest.starts_with('/'))
}

/// Whether an extension may run the command C: its own, or one that is open to extensions and says what it needs.
fn open_to(caller: &Caller, c: &bod::Command) -> bool {
    is_own(caller, &c.id.0) || (c.exposure == bod::Exposure::Extension && c.needs.is_some())
}

/// The command ID, when the extension may be told of it.
fn visible<'a>(
    registry: &'a bod::Registry,
    caller: &Caller,
    id: &str,
) -> Result<&'a bod::Command, Error> {
    registry
        .get(id)
        .filter(|c| open_to(caller, c))
        .ok_or_else(|| err(ErrorKind::NotFound, "There is no such command."))
}

impl Editor {
    /// The one check of a command's needs, before its handler runs. A command that does not say what it needs is closed.
    fn may_run(&self, caller: &Caller, registry: &bod::Registry, id: &str) -> Result<(), Error> {
        let Some(c) = registry.get(id) else {
            return Ok(());
        };
        let Some(needs) = &c.needs else {
            return Err(err(
                ErrorKind::Refused,
                "The command does not say what it needs, so no extension runs it.",
            ));
        };
        // what an agent started runs extensions' commands, never the editor's
        if matches!(caller.origin, bod::Origin::Agent(_))
            && !(id.starts_with("ext/") && self.agent_allows(caller, AgentAct::Run(id)))
        {
            return Err(err(ErrorKind::Refused, "The agent may not run this."));
        }
        let document = caller.place.as_ref().map_or(0, |p| p.document);
        for need in needs {
            match need {
                bod::Need::Read => {
                    self.may_read(caller, document, Through::Number)?;
                }
                bod::Need::Change => {
                    self.may_change(caller, document)?;
                }
                bod::Need::SettingsRead(key) => self.may_setting(caller, key, false)?,
                bod::Need::SettingsSet(key) => self.may_setting(caller, key, true)?,
                bod::Need::Ask => self.may_ask(caller)?,
            }
        }
        Ok(())
    }
}

impl api::keys::Api for Editor {
    fn bind(
        &mut self,
        caller: &Caller,
        chord: String,
        command: String,
        context: String,
    ) -> Result<(), Error> {
        self.on(caller)?;
        // an extension binds its own commands, and commands that are open to extensions: not the editor's
        match self.registry().get(&command) {
            Some(c) if open_to(caller, c) => {}
            Some(_) => {
                return Err(err(
                    ErrorKind::Refused,
                    "An extension binds its own commands and the ones open to extensions.",
                ));
            }
            None => return Err(err(ErrorKind::NotFound, "There is no such command.")),
        }
        let by = bod::Origin::Extension(caller.extension.clone());
        match self.change_keys(|k| k.bind_by(&by, &chord, &command, &context)) {
            Ok(()) => Ok(()),
            Err(e) => {
                // a refused binding is kept as a wanted one, and the user is offered another key for it
                if e.kind() == villa::Kind::Refused
                    && let Ok(from) = lykill::parse_chord(&chord)
                {
                    let body = format!(
                        "The extension `{}` asked for `{chord}` for `{command}`: {}",
                        caller.extension,
                        e.message()
                    );
                    self.offer_rebind(
                        "A key binding was refused",
                        &caller.extension,
                        &command,
                        from,
                        body,
                    );
                }
                Err(fail(e))
            }
        }
    }

    fn resolve(
        &mut self,
        caller: &Caller,
        chord: String,
        context: String,
    ) -> Result<String, Error> {
        self.on(caller)?;
        // the context is `term=value` pairs and bare flags, separated by commas
        let mut cx = lykill::KeyContext::new();
        for part in context.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            cx = match part.split_once('=') {
                Some((k, v)) => cx.with(k.trim(), v.trim()),
                None => cx.with_flag(part, true),
            };
        }
        let chord = lykill::parse_chord(&chord).map_err(fail)?;
        Ok(match self.keys().resolve(&chord, &cx) {
            lykill::Resolution::Command(c) => c,
            lykill::Resolution::Prefix => "prefix".to_string(),
            lykill::Resolution::None => String::new(),
        })
    }
}

impl api::settings::Api for Editor {
    fn get(&mut self, caller: &Caller, key: String) -> Result<String, Error> {
        self.on(caller)?;
        self.may_setting(caller, &key, false)?;
        // read where the call is
        let scope = match (&self.facts, &caller.place) {
            (Some(f), Some(place)) => f.scope(place),
            _ => skipan::Scope::default(),
        };
        let v = self
            .settings
            .snapshot()
            .value_in(&key, &scope)
            .map_err(fail)?;
        Ok(v.to_string())
    }

    fn set(
        &mut self,
        caller: &Caller,
        key: String,
        value: String,
        at: api::settings::ScopedLevel,
        scope_id: String,
    ) -> Result<(), Error> {
        self.on(caller)?;
        self.may_setting(caller, &key, true)?;
        let level = match at {
            api::settings::ScopedLevel::Stream => skipan::Level::Stream,
            api::settings::ScopedLevel::Language => skipan::Level::Language,
            api::settings::ScopedLevel::Document => skipan::Level::Document,
            api::settings::ScopedLevel::Pane => skipan::Level::Pane,
        };
        let value: Value = serde_json::from_str(&value)
            .map_err(|_| err(ErrorKind::Invalid, "The value is not JSON."))?;
        // the generated `Api` gives no token: an extension's call runs on the host's own thread, which no runtime owns
        let settings = &mut self.settings;
        saman::entry(|b| {
            settings.set_by_extension(b, &caller.extension, &key, value, level, &scope_id)
        })
        .map_err(fail)?
        .map_err(fail)
    }

    /// The level a value comes from, and no more: a file's path is the user's business.
    fn provenance(&mut self, caller: &Caller, key: String) -> Result<String, Error> {
        self.on(caller)?;
        self.may_setting(caller, &key, false)?;
        Ok(self
            .settings
            .provenance(&key)
            .map_err(fail)?
            .level
            .name()
            .to_string())
    }
}

impl api::ask::Api for Editor {
    fn choose(
        &mut self,
        caller: &Caller,
        title: String,
        body: String,
        choices: Vec<String>,
        default_choice: String,
        timeout_ms: u32,
    ) -> Result<u64, Error> {
        self.on(caller)?;
        self.may_ask(caller)?;
        // an extension's question always has a timeout, and a short one: the user is not held up by it
        if timeout_ms == 0 || timeout_ms > MAX_QUESTION_MS {
            return Err(err(
                ErrorKind::Invalid,
                "A question's timeout is from 1 ms to 5 minutes.",
            ));
        }
        let own = self
            .questions
            .iter()
            .filter(|p| p.extension == caller.extension)
            .count();
        if own >= MAX_PER_EXTENSION {
            return Err(err(ErrorKind::Refused, "Too many questions are open."));
        }
        let choices: Vec<spurn::Choice> = choices
            .iter()
            .filter(|c| !c.is_empty())
            .map(|c| spurn::Choice::new(c, c))
            .collect();
        let q = spurn::Question::new(
            &title,
            &body,
            choices,
            &default_choice,
            Some(Duration::from_millis(u64::from(timeout_ms))),
            spurn::Origin::Extension(caller.extension.clone()),
        )
        .map_err(fail)?;
        self.next_question += 1;
        let id = self.next_question;
        let task = self.ask.choose(q);
        self.questions.push(Pending {
            extension: caller.extension.clone(),
            asked: Asked {
                call: caller.call,
                origin: caller.origin.clone(),
                via: caller.via.clone(),
                place: caller.place.clone(),
            },
            id,
            task,
        });
        Ok(id)
    }
}

impl api::notices::Api for Editor {
    fn post(
        &mut self,
        caller: &Caller,
        at: api::notices::Level,
        title: String,
        body: String,
        key: String,
    ) -> Result<u64, Error> {
        self.on(caller)?;
        let level = tidindi::Level::from_name(at.as_str())
            .ok_or_else(|| err(ErrorKind::Invalid, "Not a level."))?;
        // the key is the extension's own: two extensions with the key `disk` have two notices
        let key =
            (!key.is_empty()).then(|| tidindi::DedupTag(format!("{}/{key}", caller.extension)));
        let held = self.live_notices(&caller.extension);
        let id = self.notices.post(tidindi::Notice {
            level,
            title,
            text: body,
            key,
            ..tidindi::Notice::default()
        });
        // a posting that updates one of the extension's own notices adds none; any other is capped
        if !self.owners.contains_key(&id.0) {
            if held >= MAX_PER_EXTENSION {
                self.notices.dismiss(id).map_err(fail)?;
                return Err(err(ErrorKind::Refused, "Too many notices are open."));
            }
            self.owners.insert(id.0, caller.extension.clone());
        }
        Ok(id.0)
    }

    fn dismiss(&mut self, caller: &Caller, id: u64) -> Result<(), Error> {
        self.on(caller)?;
        match self.owners.get(&id) {
            Some(owner) if *owner == caller.extension => {
                self.owners.remove(&id);
                self.notices.dismiss(tidindi::NoticeId(id)).map_err(fail)
            }
            // another extension's notice, or the editor's own: not the caller's to touch
            Some(_) | None => Err(err(
                ErrorKind::Refused,
                "That notice is not yours to dismiss.",
            )),
        }
    }
}

/// The UI's side of the `ui` interface, held by its owner (`mynd`'s documents): the editor checks every call against
/// the types the extension declared and hands this the valid ones. Names are qualified, `<extension>.<type>`.
pub trait UiSurface: Send {
    /// Declare model type NAME with FIELDS.
    fn register_type(&mut self, name: &str, fields: &[api::ui::FieldDef]) -> Result<(), Error>;
    /// Make an object of type NAME; its number.
    fn make(&mut self, name: &str) -> Result<u64, Error>;
    /// Apply OPS to object ID as one version.
    fn patch(&mut self, id: u64, ops: &[api::ui::ModelOp]) -> Result<(), Error>;
    /// The extension's handle to object ID is gone.
    fn forget(&mut self, id: u64);
    /// Show document DOCUMENT on ARGS; the pane's number.
    fn show(
        &mut self,
        document: &str,
        args: &[api::ui::Value],
        placement: api::ui::PlacementIntent,
    ) -> Result<u64, Error>;
    /// The text of rows FROM to TO of PANE.
    fn read(&mut self, pane: u64, from: u32, to: u32) -> Result<String, Error>;
}

/// The most model types one extension may declare, and the most fields of one.
pub const MAX_TYPES: usize = 64;
pub const MAX_FIELDS: usize = 64;

/// A model handle an extension holds: its owner, its type, and the surface's object (or why there is none).
struct Held {
    extension: String,
    ty: String,
    made: Result<u64, Error>,
}

/// The model types an extension declared, the handles it holds, and the patches of components that wait for the frame.
#[derive(Default)]
pub(crate) struct UiState {
    surface: Option<Box<dyn UiSurface>>,
    types: BTreeMap<String, Vec<api::ui::FieldDef>>,
    held: BTreeMap<u64, Held>,
    /// The panes that a `show` of an extension opened: the only ones it reads.
    panes: BTreeMap<u64, String>,
    next: u64,
    queued: Vec<(String, u64, Vec<api::ui::ModelOp>)>,
}

fn valid_type_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn qualified(extension: &str, name: &str) -> String {
    format!("{extension}.{name}")
}

fn kind_fits(k: api::ui::FieldKind, v: &api::ui::Value) -> bool {
    matches!(
        (k, v),
        (api::ui::FieldKind::String, api::ui::Value::Text(_))
            | (api::ui::FieldKind::Number, api::ui::Value::Number(_))
            | (api::ui::FieldKind::Bool, api::ui::Value::Flag(_))
    )
}

impl Editor {
    /// Gives the `ui` interface its UI (the documents' owner). Until then every call that needs it is `unavailable`.
    pub fn set_ui(&mut self, surface: Box<dyn UiSurface>) {
        self.ui.surface = Some(surface);
    }

    fn ui_surface(&mut self) -> Result<&mut dyn UiSurface, Error> {
        match self.ui.surface.as_deref_mut() {
            Some(s) => Ok(s),
            None => Err(err(ErrorKind::Unavailable, "The editor has no UI yet.")),
        }
    }

    /// Apply the patches components made since the last frame, in order (the frame calls this once). A patch the UI
    /// refused is returned with its extension, since the guest that made it is gone from the call.
    pub fn apply_queued_patches(&mut self) -> Vec<(String, Error)> {
        let queued = std::mem::take(&mut self.ui.queued);
        let mut refused = Vec::new();
        for (extension, rep, ops) in queued {
            if let Err(e) = self.patch_now(rep, &ops) {
                refused.push((extension, e));
            }
        }
        refused
    }

    fn patch_now(&mut self, rep: u64, ops: &[api::ui::ModelOp]) -> Result<(), Error> {
        let id = match self.ui.held.get(&rep) {
            Some(Held { made: Ok(id), .. }) => *id,
            Some(Held { made: Err(e), .. }) => return Err(e.clone()),
            // the handle was dropped before the frame: the patch has no object
            None => return Ok(()),
        };
        self.ui_surface()?.patch(id, ops)
    }
}

impl api::ui::Api for Editor {
    fn model_new(&mut self, caller: &Caller, type_name: String) -> u64 {
        self.ui.next += 1;
        let rep = self.ui.next;
        let name = qualified(&caller.extension, &type_name);
        let made = if let Err(off) = self.on(caller) {
            Err(off)
        } else if self.ui.types.contains_key(&name) {
            match self.ui_surface() {
                Ok(s) => s.make(&name),
                Err(e) => Err(e),
            }
        } else {
            Err(err(
                ErrorKind::NotFound,
                &format!("The model type `{type_name}` was not registered."),
            ))
        };
        self.ui.held.insert(
            rep,
            Held {
                extension: caller.extension.clone(),
                ty: name,
                made,
            },
        );
        rep
    }

    fn model_patch(
        &mut self,
        caller: &Caller,
        rep: u64,
        ops: Vec<api::ui::ModelOp>,
    ) -> Result<(), Error> {
        self.on(caller)?;
        let held = self
            .ui
            .held
            .get(&rep)
            .filter(|h| h.extension == caller.extension)
            .ok_or_else(|| err(ErrorKind::NotFound, "That model is not yours."))?;
        if let Err(e) = &held.made {
            return Err(e.clone());
        }
        let fields = self.ui.types.get(&held.ty).cloned().unwrap_or_default();
        for op in &ops {
            if let api::ui::ModelOp::Set(s) = op {
                let Some(f) = fields.iter().find(|f| f.name == s.name) else {
                    return Err(err(
                        ErrorKind::Invalid,
                        &format!("The type has no field `{}`.", s.name),
                    ));
                };
                if !kind_fits(f.kind, &s.value) {
                    return Err(err(
                        ErrorKind::Invalid,
                        &format!("The field `{}` holds another kind of value.", s.name),
                    ));
                }
            }
        }
        match caller.host {
            // a script is in the frame already: its patch is one version at once
            crate::HostKind::Luau => self.patch_now(rep, &ops),
            // a component's patch waits for the next frame, so a guest never changes what a frame is drawing
            crate::HostKind::Wasm => {
                self.ui.queued.push((caller.extension.clone(), rep, ops));
                Ok(())
            }
        }
    }

    fn model_dropped(&mut self, _caller: &Caller, rep: u64) {
        self.drop_model(rep);
    }

    fn register_type(
        &mut self,
        caller: &Caller,
        name: String,
        fields: Vec<api::ui::FieldDef>,
    ) -> Result<(), Error> {
        self.on(caller)?;
        if !valid_type_name(&name) {
            return Err(err(
                ErrorKind::Invalid,
                "A type's name is letters, digits and `_`, up to 64.",
            ));
        }
        if fields.is_empty() || fields.len() > MAX_FIELDS {
            return Err(err(ErrorKind::Invalid, "A type has 1 to 64 fields."));
        }
        let mut seen = std::collections::BTreeSet::new();
        for f in &fields {
            if !valid_type_name(&f.name) || !seen.insert(f.name.clone()) {
                return Err(err(
                    ErrorKind::Invalid,
                    "A field's name is letters, digits and `_`, and is not used twice.",
                ));
            }
        }
        let name = qualified(&caller.extension, &name);
        let own = self
            .ui
            .types
            .keys()
            .filter(|k| k.starts_with(&format!("{}.", caller.extension)))
            .count();
        if !self.ui.types.contains_key(&name) && own >= MAX_TYPES {
            return Err(err(ErrorKind::Refused, "Too many model types."));
        }
        self.ui_surface()?.register_type(&name, &fields)?;
        self.ui.types.insert(name, fields);
        Ok(())
    }

    fn show(
        &mut self,
        caller: &Caller,
        document: String,
        args: Vec<api::ui::Value>,
        placement: api::ui::PlacementIntent,
    ) -> Result<u64, Error> {
        self.on(caller)?;
        if caller.place.is_none() || !self.agent_allows(caller, AgentAct::Show) {
            return Err(err(
                ErrorKind::Refused,
                "A call that nobody made from a place opens nothing.",
            ));
        }
        // an extension shows its own documents only
        let own = format!("ext/{}/{document}", caller.extension);
        let pane = self.ui_surface()?.show(&own, &args, placement)?;
        self.ui.panes.insert(pane, caller.extension.clone());
        Ok(pane)
    }

    fn read(&mut self, caller: &Caller, pane: u64, from: u32, to: u32) -> Result<String, Error> {
        self.on(caller)?;
        if self.ui.panes.get(&pane) != Some(&caller.extension) {
            return Err(err(ErrorKind::NotFound, "There is no such pane."));
        }
        if to.saturating_sub(from) > MAX_READ_ROWS {
            return Err(err(ErrorKind::Refused, "Too many rows."));
        }
        self.ui_surface()?.read(pane, from, to)
    }
}
