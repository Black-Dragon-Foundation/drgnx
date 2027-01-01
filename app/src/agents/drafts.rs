//! What the user writes to an agent and did not send yet: one text for each session, in all places that show its field. It
//! is a document of its own (`skjal`), so it has an undo, and a journal, from which it is there again after a restart.
//!
//! A message has a request number that is made from the text and from the step of the document that wrote it. The hub takes a
//! number once, also after a restart, so the same message is never sent two times: when nobody knows whether it came, it is
//! sent again with its number. The text goes out of the field only when the hub has it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use lykill::{KeyCode, KeyEvent, Named};
use runstav::methods::agent_rows::{AgentRow, RowLife};
use serde_json::{Value, json};
use skjal::{Document, Unread, WhyUnread};
use skra::{DocId, Journal, WriterId};
use tidindi::{Action, DedupTag, Level, Notice};

use super::chat::Place;
use super::start::NEW;
use super::{Got, Told};
use crate::explorer::DEADLINE;
use crate::frame::{App, Changed};
use crate::keys::typed;
use crate::link::Msg;
use crate::scm::MESSAGE_DRAFT;
use crate::work::WORK_DRAFT;

/// A message on its way.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Sending {
    request: String,
    text: String,
    /// The start of the draft that it is: what goes out of the field when the hub has it.
    raw: String,
    /// The number of the connection that it went on.
    connection: u64,
    /// The connection ended before the answer.
    pub unsure: bool,
}

/// What the user typed for a field that was not there yet.
#[derive(Clone, Debug, PartialEq)]
enum Early {
    Text(String),
    Back,
    /// The message goes: from this window.
    Send(u64),
}

#[derive(Default)]
struct Draft {
    doc: Option<DocId>,
    /// The number of the read of its journal that it waits for: the answer of an older one is not its text.
    reads: Option<u64>,
    /// It had a text when the editor ended: until its journal is read, it counts as one that has.
    kept: bool,
    sending: Option<Sending>,
    early: Vec<Early>,
}

/// A message whose conversation is gone, until the user closes its notice.
#[derive(Default)]
pub(super) struct Lost {
    pub text: String,
    /// Its journal still keeps the text: the user has not copied it.
    journal: bool,
}

/// The key of the notice of a lost message is this and its session.
const LOST: &str = "agents:lost-draft:";

/// The drafts of the open project, by session.
#[derive(Default)]
pub(super) struct Drafts {
    all: BTreeMap<String, Draft>,
    /// The reads of journals so far.
    read_count: u64,
    /// The messages of conversations that are gone, by session.
    pub lost: BTreeMap<String, Lost>,
}

impl Drafts {
    pub(super) fn sending(&self, session: &str) -> Option<&Sending> {
        self.all.get(session)?.sending.as_ref()
    }

    /// The document of the draft for SESSION, when it is read.
    pub(super) fn doc(&self, session: &str) -> Option<DocId> {
        self.all.get(session)?.doc
    }
}

/// The id of the document of the draft for SESSION.
fn id_of(session: &str) -> DocId {
    skra::doc_id_of(Path::new(&format!("agents-draft/{session}")))
}

/// The document of the draft ID with its text of before, from its journal under ROOT; and the journal that could not be
/// read, which is set aside.
fn restore(
    b: &saman::Blocking,
    root: &Path,
    id: DocId,
) -> villa::Result<(Document, Option<Unread>)> {
    // another run of the editor has it: what is written here is not kept
    if Journal::held_elsewhere(b, root, id)? {
        return Ok((Document::untitled(id), None));
    }
    match Document::restore(b, root, id, None) {
        // all of it was sent: the steps of old messages are not kept
        Ok(d) if d.buffer().len_chars() == 0 => {
            drop(d);
            forget(b, root, id);
            Ok((Document::restore(b, root, id, None)?, None))
        }
        Ok(d) => Ok((d, None)),
        Err(e) => {
            let why = WhyUnread::of(&e);
            if matches!(why, WhyUnread::Failed(_)) {
                return Err(e);
            }
            let folder = Journal::set_aside(b, root, id)?;
            tracing::warn!("a draft is set aside in {}: {e}", folder.display());
            let path = None;
            let doc = Document::restore(b, root, id, None)?;
            Ok((doc, Some(Unread { path, folder, why })))
        }
    }
}

/// The journal of the draft ID, which nobody has open, keeps no text.
fn forget(b: &saman::Blocking, root: &Path, id: DocId) {
    if let Err(e) = Journal::forget_left(b, root, id, &|_| Ok(true), &|_| true) {
        tracing::debug!("the journal of a draft keeps its old steps: {e}");
    }
}

/// TEXT with what was typed for it before it was there. A message that was to go (`Send`) stays in the field.
fn typed_early(mut text: String, early: &[Early]) -> String {
    for piece in early {
        match piece {
            Early::Text(more) => text.push_str(more),
            Early::Back => {
                text.pop();
            }
            Early::Send(_) => {}
        }
    }
    text
}

/// The letters EARLY, typed by BY for a field that was not there yet, go into the journal of the draft ID under ROOT.
fn keep_letters(
    b: &saman::Blocking,
    root: &Path,
    id: DocId,
    by: WriterId,
    early: &[Early],
) -> villa::Result<Option<Unread>> {
    let (mut doc, unread) = restore(b, root, id)?;
    let all = doc.buffer();
    let del = all.len_chars();
    let text = all.slice(0..del).to_string();
    let ins = typed_early(text.clone(), early);
    if ins != text {
        doc.edit(b, by, vefr::Edit { at: 0, del, ins })?;
        if let Some(trouble) = doc.trouble() {
            return Err(villa::Error::unavailable(format!(
                "The journal did not take the text: {trouble:?}"
            )));
        }
        doc.sync_journal(b)?;
    }
    Ok(unread)
}

/// The notice of a message that stays in memory only, because of E.
fn not_kept(e: &villa::Error) -> Notice {
    Notice {
        source: "agents".into(),
        level: Level::Warning,
        title: "Your message is not kept over a restart".to_owned(),
        text: e.to_string(),
        key: Some(DedupTag("agents:draft".to_owned())),
        ..Notice::default()
    }
}

/// Whether the draft SESSION is a message to one agent.
fn of_an_agent(session: &str) -> bool {
    let other = [NEW, MESSAGE_DRAFT, WORK_DRAFT];
    !other.iter().any(|of| session.starts_with(of))
}

/// Whether the agent ROW takes a message at all.
pub(super) fn takes_text(row: &AgentRow) -> bool {
    !row.is_outside() && !matches!(row.life, RowLife::Ended { .. })
}

impl App {
    /// The document of the draft for SESSION; none while its journal is read.
    pub(crate) fn draft_doc(&mut self, session: &str) -> Option<DocId> {
        // the conversation is gone: its journal is for the notice, and no field reads it
        if self
            .team
            .drafts
            .lost
            .get(session)
            .is_some_and(|l| l.journal)
        {
            return None;
        }
        let draft = self.team.drafts.all.entry(session.to_owned()).or_default();
        if draft.doc.is_some() || draft.reads.is_some() {
            return draft.doc;
        }
        let id = id_of(session);
        let Some(files) = self.unsaved.journals.as_deref() else {
            // an app that keeps no text
            let doc = self.docs.documents().open_text(Document::untitled(id));
            draft.doc = Some(doc);
            return draft.doc;
        };
        self.team.drafts.read_count += 1;
        let read = self.team.drafts.read_count;
        draft.reads = Some(read);
        let root = runstav::paths::draft_journals_by(files);
        let session = session.to_owned();
        self.work_then(
            "app:agents-draft",
            move |b| restore(b, &root, id),
            move |app, got| app.draft_read(&session, (id, read), got),
        );
        None
    }

    fn draft_read(
        &mut self,
        session: &str,
        (id, read): (DocId, u64),
        got: villa::Result<(Document, Option<Unread>)>,
    ) {
        let drafts = &mut self.team.drafts.all;
        let Some(draft) = drafts.get_mut(session).filter(|d| d.reads == Some(read)) else {
            // the project was closed meanwhile, or the field was read again since
            return;
        };
        let (doc, unread) = got.unwrap_or_else(|e| {
            self.notices.post(not_kept(&e));
            (Document::untitled(id), None)
        });
        draft.reads = None;
        draft.doc = Some(self.docs.documents().open_text(doc));
        if let Some(u) = unread {
            self.notices.post(crate::unsaved::unread(&u));
        }
    }

    /// The document of each message that is not sent, by its session. The text of the form "New agent" is no message to
    /// one, and a commit message is of Source Control ([`MESSAGE_DRAFT`]).
    pub(super) fn drafts_kept(&self) -> Vec<(String, DocId)> {
        let docs = self.docs.docs();
        let has = |d: &Draft| match d.doc {
            Some(doc) => docs
                .text_doc(doc, |d| d.buffer().len_chars() > 0)
                .unwrap_or(false),
            None => d.kept,
        };
        let all = self.team.drafts.all.iter();
        let lost = self.team.drafts.lost.iter();
        all.filter(|(session, d)| of_an_agent(session) && has(d))
            .map(|(session, _)| session)
            // a message whose notice stands is read again after a restart
            .chain(lost.filter(|(_, l)| l.journal).map(|(session, _)| session))
            .map(|session| (session.clone(), id_of(session)))
            .collect()
    }

    /// The messages DRAFTS were not sent when the editor ended: they are read now, so one whose agent is gone is not lost
    /// without a word ([`App::end_drafts`]).
    pub(super) fn drafts_back(&mut self, drafts: &[(String, DocId)]) {
        for (session, _) in drafts {
            let draft = self.team.drafts.all.entry(session.clone()).or_default();
            draft.kept = true;
            self.draft_doc(session);
        }
    }

    /// A project goes: the drafts of its sessions (OF; none: all drafts) are in their journals.
    pub(super) fn close_drafts(&mut self, of: Option<&BTreeSet<String>>) {
        let goes = |session: &String| of.is_none_or(|of| of.contains(session));
        // the notices of lost messages come back with their project
        let lost = self.team.drafts.lost.keys();
        let closed: Vec<String> = lost.filter(|s| goes(s)).cloned().collect();
        for session in closed {
            self.team.drafts.lost.remove(&session);
            self.notices.post(Notice {
                source: "agents".into(),
                key: Some(DedupTag(format!("{LOST}{session}"))),
                clear: true,
                ..Notice::default()
            });
        }
        let all = std::mem::take(&mut self.team.drafts.all);
        let (going, stays): (BTreeMap<_, _>, BTreeMap<_, _>) =
            all.into_iter().partition(|(session, _)| goes(session));
        self.team.drafts.all = stays;
        for (session, draft) in going {
            let closed: Option<Box<dyn std::any::Any + Send>> = match draft.doc {
                Some(doc) => Some(Box::new(self.docs.documents().close_text(doc))),
                None => None,
            };
            self.keep_letters_of(&session, draft.early, closed, None);
        }
    }

    /// The letters EARLY of the field of SESSION, which goes, are written into its journal off this thread: after each
    /// read that was asked before, and before each that is asked later. CLOSED, its document, goes first. DONE is told at
    /// the end.
    fn keep_letters_of(
        &mut self,
        session: &str,
        early: Vec<Early>,
        closed: Option<Box<dyn std::any::Any + Send>>,
        done: Option<mpsc::Sender<()>>,
    ) {
        let files = self.unsaved.journals.as_deref();
        let Some(files) = files.filter(|_| !early.is_empty()) else {
            if let Some(closed) = closed {
                self.drop_later(closed);
            }
            return;
        };
        let root = runstav::paths::draft_journals_by(files);
        let id = id_of(session);
        let by = self.docs.documents().user_writer();
        self.work_then(
            "app:agents-draft-early",
            move |b| {
                drop(closed);
                let got = keep_letters(b, &root, id, by, &early);
                // logged here: when the editor ends, no turn takes the answer
                if let Err(e) = &got {
                    tracing::warn!("letters of a message are not kept: {e}");
                }
                if let Some(done) = done {
                    saman::delivered(done.send(()), "the end of the editor");
                }
                got
            },
            |app, got| match got {
                Ok(Some(unread)) => drop(app.notices.post(crate::unsaved::unread(&unread))),
                Ok(None) => {}
                Err(e) => drop(app.notices.post(not_kept(&e))),
            },
        );
    }

    /// The places name each message whose letters wait for its field: before they are written without the drafts of
    /// this editor, at a project change and at the end. Its agent can be gone when the places are read again.
    pub(crate) fn keep_waiting(&mut self) {
        for d in self.team.drafts.all.values_mut() {
            d.kept |= d.early.iter().any(|e| matches!(e, Early::Text(_)));
        }
    }

    /// What was typed for message fields that are not there yet is in their journals: before the editor ends. A disk
    /// that does not answer has WITHIN.
    pub(crate) fn keep_early(
        &mut self,
        b: &saman::Blocking,
        within: Duration,
    ) -> villa::Result<()> {
        self.run_early(b);
        self.keep_waiting();
        let waits: Vec<(String, Vec<Early>)> = self
            .team
            .drafts
            .all
            .iter_mut()
            .filter(|(_, d)| d.doc.is_none() && !d.early.is_empty())
            .map(|(session, d)| {
                // a read on its way answers with the text of before: the field reads again
                d.reads = None;
                (session.clone(), std::mem::take(&mut d.early))
            })
            .collect();
        let (done, ended) = mpsc::channel();
        for (session, early) in waits {
            self.keep_letters_of(&session, early, None, Some(done.clone()));
        }
        drop(done);
        // one answer for each, and then the channel's end
        loop {
            match saman::recv_timeout(b, &ended, within) {
                Ok(()) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err(villa::Error::timeout(
                        "The journal of a message did not take its letters in time.",
                    ));
                }
            }
        }
    }

    pub(crate) fn draft_text(&self, doc: DocId) -> String {
        let docs = self.docs.docs();
        let text = docs.text_doc(doc, |d| {
            let all = d.buffer();
            all.slice(0..all.len_chars()).to_string()
        });
        text.unwrap_or_default()
    }

    /// The message in the field of SESSION goes to its agent. One that nobody knows the end of is sent again as it was.
    pub(super) fn send_draft(&mut self, os: u64, session: &str) -> villa::Result<()> {
        let Some(doc) = self.team.drafts.doc(session) else {
            return Ok(());
        };
        if self.paste_waits(doc) {
            return Err(villa::Error::invalid(
                "The text that you paste is not here yet.",
            ));
        }
        let raw = self.draft_text(doc);
        let step = self.docs.docs().text_doc(doc, |d| d.version().clone())?;
        let Some(draft) = self.team.drafts.all.get_mut(session) else {
            return Ok(());
        };
        match &mut draft.sending {
            Some(s) if !s.unsure => return Ok(()),
            Some(_) => {}
            none => {
                let text = raw.trim();
                if text.is_empty() {
                    return Ok(());
                }
                let of = format!("{session}\n{step:?}\n{text}");
                let hash = skra::content_hash(of.as_bytes());
                let request: String = hash.iter().take(16).map(|b| format!("{b:02x}")).collect();
                *none = Some(Sending {
                    request,
                    text: text.to_owned(),
                    raw,
                    connection: 0,
                    unsure: false,
                });
            }
        }
        self.ask_send(os, session)
    }

    /// The hub gets the message of SESSION that is on its way.
    fn ask_send(&mut self, os: u64, session: &str) -> villa::Result<()> {
        let draft = self.team.drafts.all.get_mut(session);
        let Some(draft) = draft else {
            return Ok(());
        };
        let link = self.link.as_ref().filter(|l| l.connection().is_some());
        let Some(link) = link else {
            // nothing went out: an unsure one waits for the next connection
            draft.sending = draft.sending.take().filter(|s| s.unsure);
            return Err(villa::Error::unavailable(
                "The hub is not connected. Your text stays in the field.",
            ));
        };
        let Some(s) = draft.sending.as_mut() else {
            return Ok(());
        };
        (s.unsure, s.connection) = (false, link.connection_of_a_call());
        let params = json!({ "id": session, "text": s.text, "request": s.request });
        let call = link
            .hub()
            .call::<_, Value>("agents/send", &params, DEADLINE);
        let (link, session, request) = (link.clone(), session.to_owned(), s.request.clone());
        let pool = link.pool().clone();
        pool.spawn("app:agents-send", async move {
            let result = Arc::new(call.await);
            let got = Got::Sent {
                os,
                session,
                request,
                result,
            };
            link.tell(Msg::Agents(Box::new(Told(got))));
        })
        .detach("a message to an agent ends with the hub's answer");
        self.team.revision += 1;
        Ok(())
    }

    /// The hub answers again: the messages of which nobody knows the end are sent again, with their numbers.
    pub(super) fn send_unsure(&mut self) {
        let all = self.team.drafts.all.iter();
        let unsure = all.filter(|(_, d)| d.sending.as_ref().is_some_and(|s| s.unsure));
        let unsure: Vec<String> = unsure.map(|(s, _)| s.clone()).collect();
        for session in unsure {
            if let Err(e) = self.ask_send(0, &session) {
                tracing::debug!("a message waits for the next connection: {e}");
            }
        }
    }

    /// What became of the message REQUEST for SESSION, which window OS sent.
    pub(super) fn draft_sent(
        &mut self,
        b: &saman::Blocking,
        (os, session, request): (u64, &str, &str),
        result: &villa::Result<Value>,
    ) {
        let Some(draft) = self.team.drafts.all.get_mut(session) else {
            return;
        };
        let doc = draft.doc;
        let sending = &mut draft.sending;
        let Some(sent) = sending.take_if(|s| s.request == request) else {
            return;
        };
        self.team.revision += 1;
        match result {
            Ok(_) => {
                let Some(doc) = doc else {
                    return;
                };
                self.take_out(b, doc, &sent.raw);
            }
            Err(e) => {
                let ended = matches!(e.kind(), villa::Kind::Unavailable | villa::Kind::Timeout);
                if ended && erindi::sent(e) != Some(false) {
                    let now = self.link.as_ref().and_then(crate::link::Link::connection);
                    let other = now.is_some_and(|now| now != sent.connection);
                    let unsure = Sending {
                        unsure: true,
                        ..sent
                    };
                    if let Some(draft) = self.team.drafts.all.get_mut(session) {
                        draft.sending = Some(unsure);
                    }
                    // the hub was back before this end was known
                    if other && let Err(e) = self.ask_send(os, session) {
                        tracing::debug!("a message waits for the next connection: {e}");
                    }
                    return;
                }
                self.command_failed_in(os, "agent.send", e);
            }
        }
    }

    /// RAW, which the hub has, goes out of the field DOC. What the user wrote after it stays.
    pub(super) fn take_out(&mut self, b: &saman::Blocking, doc: DocId, raw: &str) {
        let now = self.draft_text(doc);
        if let Some(rest) = now.strip_prefix(raw) {
            self.put_draft(b, doc, rest.trim_start_matches('\n'));
        }
    }

    /// RAW was the draft SESSION of a project that is not open now, and the hub has it: its journal keeps nothing, when that
    /// is all of its text.
    pub(super) fn forget_sent(&self, session: &str, raw: String) {
        let Some(files) = self.unsaved.journals.as_deref() else {
            return;
        };
        let root = runstav::paths::draft_journals_by(files);
        let id = id_of(session);
        self.work_then(
            "app:agents-draft-end",
            move |b| {
                if Journal::held_elsewhere(b, &root, id)? {
                    return Ok(());
                }
                let doc = Document::restore(b, &root, id, None)?;
                let all = doc.buffer();
                let same = all.slice(0..all.len_chars()) == *raw;
                drop(doc);
                if same {
                    forget(b, &root, id);
                }
                Ok(())
            },
            |_, got| {
                if let Err(e) = got {
                    tracing::debug!("a message that was sent is still in its journal: {e}");
                }
            },
        );
    }

    /// The draft whose field window OS is about to have: a command gave it the keys, and no frame has shown it with them.
    fn draft_ahead(&self, os: u64) -> Option<(Place, String)> {
        if self.palette.at.is_some() {
            return None;
        }
        let wanted = self.docs.docs().wanted_view(os)?;
        if let Some(key) = self.start_draft(wanted) {
            return Some((Place::Dock(os), key));
        }
        let place = self.team.chats.place_of_field(wanted)?;
        Some((place, self.session_at(place)?))
    }

    /// The key EV of window OS, when its keys are on their way to a message field that is not there yet: it is kept for the
    /// field, in order. None: no field is on its way, or it is no key for a text.
    pub(super) fn early_key(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        ev: KeyEvent,
    ) -> Option<Changed> {
        let (place, session) = self.draft_ahead(os)?;
        let form = session.starts_with(NEW);
        let held = self.team.press.as_ref().is_some_and(|p| p.held);
        let early = match ev.key {
            // the way back does not wait for the text
            KeyCode::Named(Named::Escape)
                if matches!(place, Place::Dock(_))
                    && !ev.ctrl
                    && !ev.alt
                    && !ev.sup
                    && !ev.shift =>
            {
                return Some(self.agents_do(os, "agent.back"));
            }
            KeyCode::Named(Named::Enter) if !ev.alt && !ev.sup => {
                let sends = if form { ev.ctrl } else { !ev.ctrl && !ev.shift };
                match (sends, held) {
                    (true, true) => return Some(Changed::Nothing),
                    (true, false) => Early::Send(os),
                    (false, _) if ev.ctrl => return None,
                    (false, _) => Early::Text("\n".to_owned()),
                }
            }
            KeyCode::Named(Named::Backspace) if !ev.ctrl && !ev.alt && !ev.sup => Early::Back,
            _ => Early::Text(typed(&ev)?),
        };
        self.add_early(b, &session, early);
        Some(self.all_dirty())
    }

    /// TEXT of an input method for window OS, as [`App::early_key`]. Whether a field that is on its way has it now.
    pub(crate) fn early_text(&mut self, b: &saman::Blocking, os: u64, text: &str) -> bool {
        let Some((_, session)) = self.draft_ahead(os) else {
            return false;
        };
        self.add_early(b, &session, Early::Text(text.to_owned()));
        true
    }

    fn add_early(&mut self, b: &saman::Blocking, session: &str, early: Early) {
        let draft = self.team.drafts.all.entry(session.to_owned()).or_default();
        draft.early.push(early);
        self.run_early(b);
    }

    /// What was typed for a field before its text was read goes into the text, now that it is here.
    pub(crate) fn run_early(&mut self, b: &saman::Blocking) {
        let all = self.team.drafts.all.iter_mut();
        let ready = all.filter(|(_, d)| d.doc.is_some() && !d.early.is_empty());
        let ready: Vec<(String, Option<DocId>, Vec<Early>)> = ready
            .map(|(s, d)| (s.clone(), d.doc, std::mem::take(&mut d.early)))
            .collect();
        for (session, doc, early) in ready {
            let Some(doc) = doc else {
                continue;
            };
            let mut text = self.draft_text(doc);
            for pieces in early.split_inclusive(|p| matches!(p, Early::Send(_))) {
                text = typed_early(text, pieces);
                if let Some(&Early::Send(os)) = pieces.last() {
                    self.put_draft(b, doc, &text);
                    let form = session.starts_with(NEW);
                    let (id, sent) = if form {
                        ("agent.start", self.start_agent(os))
                    } else {
                        ("agent.send", self.send_draft(os, &session))
                    };
                    if let Err(e) = sent {
                        self.command_failed_in(os, id, &e);
                    }
                    text = self.draft_text(doc);
                }
            }
            self.put_draft(b, doc, &text);
        }
    }

    pub(crate) fn put_draft(&mut self, b: &saman::Blocking, doc: DocId, text: &str) {
        let docs = self.docs.documents();
        if let Err(e) = docs.put_words(b, &mut self.engine, doc, text) {
            tracing::warn!("the text of a message field did not change: {e}");
        }
    }

    /// TEXT, which waited for its turn and does not any more, is before what is in the field of SESSION.
    pub(super) fn draft_takes(&mut self, b: &saman::Blocking, session: &str, text: &str) {
        let Some(doc) = self.draft_doc(session) else {
            // no field shows it: it is not lost
            self.lose_draft(session, "the agent", text, false);
            return;
        };
        let now = self.draft_text(doc);
        let all = if now.trim().is_empty() {
            text.to_owned()
        } else {
            format!("{text}\n\n{now}")
        };
        self.put_draft(b, doc, &all);
    }

    /// The drafts for conversations that ended, or that somebody deleted, have no field any more: their text is not lost
    /// without a word, and their journals keep nothing.
    pub(super) fn end_drafts(&mut self) {
        let away = self.agents_away();
        if away || !self.team.read() {
            return;
        }
        // the message for a new agent is of no conversation
        let gone =
            |session: &str| of_an_agent(session) && !self.team.row(session).is_some_and(takes_text);
        let drafts = self.team.drafts.all.iter();
        let gone: Vec<(String, DocId)> = drafts
            // one on its way is not lost yet
            .filter(|(session, d)| gone(session) && d.sending.is_none())
            .filter_map(|(session, d)| Some((session.clone(), d.doc?)))
            .collect();
        for (session, doc) in gone {
            let name = self.team.row(&session);
            let name = name.map_or_else(|| "the agent".to_owned(), |r| r.name.clone());
            let text = self.draft_text(doc);
            self.team.drafts.all.remove(&session);
            let closed = self.docs.documents().close_text(doc);
            self.drop_later(Box::new(closed));
            if text.trim().is_empty() {
                self.forget_draft(doc);
            } else {
                let journal = self.unsaved.journals.is_some();
                self.lose_draft(&session, &name, &text, journal);
            }
        }
    }

    /// The messages of open fields that have TEXT.
    pub(crate) fn fields_with(&self, text: &str) -> Vec<DocId> {
        let docs = self.team.drafts.all.values().filter_map(|d| d.doc);
        docs.filter(|doc| self.draft_text(*doc).contains(text))
            .collect()
    }

    /// The fields of the messages DOCS close, and stay closed until [`App::fields_again`]. The documents, to be dropped
    /// before their journals are forgotten.
    pub(crate) fn close_fields(&mut self, docs: &[DocId]) -> Vec<Box<dyn std::any::Any + Send>> {
        let mut closed: Vec<Box<dyn std::any::Any + Send>> = Vec::new();
        let mut messages = Vec::new();
        for (session, draft) in &mut self.team.drafts.all {
            if !docs.contains(&id_of(session)) {
                continue;
            }
            // no read has this number: the field stays closed until [`App::fields_again`]
            draft.reads = Some(0);
            if let Some(doc) = draft.doc.take() {
                closed.push(Box::new(self.docs.documents().close_text(doc)));
            }
            if !of_an_agent(session) {
                messages.push(session.clone());
            }
        }
        for session in messages {
            self.drop_scm_message(&session);
            self.drop_work_draft(&session);
        }
        // a lost message goes too, with its notice
        let lost = self.team.drafts.lost.keys();
        let lost: Vec<String> = lost.filter(|s| docs.contains(&id_of(s))).cloned().collect();
        for session in lost {
            self.team.drafts.lost.remove(&session);
            self.notices.post(Notice {
                source: "agents".into(),
                key: Some(DedupTag(format!("{LOST}{session}"))),
                clear: true,
                ..Notice::default()
            });
        }
        self.team.revision += 1;
        closed
    }

    /// The journals of the messages DOCS were seen to: their fields read them again.
    pub(crate) fn fields_again(&mut self, docs: &[DocId]) {
        for (session, draft) in &mut self.team.drafts.all {
            if docs.contains(&id_of(session)) {
                (draft.reads, draft.kept) = (None, false);
            }
        }
        self.team.revision += 1;
    }

    /// The journal of the draft ID keeps nothing from now on.
    fn forget_draft(&self, id: DocId) {
        let Some(files) = self.unsaved.journals.as_deref() else {
            return;
        };
        let root = runstav::paths::draft_journals_by(files);
        self.work_then(
            "app:agents-draft-end",
            move |b| {
                forget(b, &root, id);
                Ok(())
            },
            |_, _| {},
        );
    }

    /// The session of the lost message that the notice NOTICE is for; none for another notice.
    pub(crate) fn lost_of(&self, notice: tidindi::NoticeId) -> Option<String> {
        let key = self.notices.get(notice)?.key?;
        key.0.strip_prefix(LOST).map(str::to_owned)
    }

    /// The lost message of SESSION goes to the clipboard of window OS: the user has it, so its journal keeps it no more.
    pub(crate) fn copy_lost(&mut self, os: u64, session: &str) -> Changed {
        let Some(lost) = self.team.drafts.lost.get_mut(session) else {
            return Changed::Nothing;
        };
        let words = lost.text.clone();
        let kept = std::mem::take(&mut lost.journal);
        let changed = self.copied_words(os, &words);
        if kept {
            self.forget_draft(id_of(session));
        }
        changed
    }

    /// The user closed the notice of the lost message of SESSION.
    pub(crate) fn drop_lost(&mut self, session: &str) {
        let lost = self.team.drafts.lost.remove(session);
        if lost.is_some_and(|l| l.journal) {
            self.forget_draft(id_of(session));
        }
    }

    /// The user can still copy TEXT, a message to the agent NAME of SESSION that has no field. JOURNAL: the draft's
    /// journal has it too.
    fn lose_draft(&mut self, session: &str, name: &str, text: &str, journal: bool) {
        let lost = self.team.drafts.lost.entry(session.to_owned()).or_default();
        if !lost.text.is_empty() {
            lost.text.push_str("\n\n");
        }
        lost.text.push_str(text);
        lost.journal |= journal;
        self.notices.post(Notice {
            source: "agents".into(),
            level: Level::Warning,
            title: format!("Your message to {name} was not sent"),
            text: "The conversation is gone. You can copy your text.".to_owned(),
            actions: vec![Action {
                id: "agent.copy-draft".to_owned(),
                label: "Copy the text".to_owned(),
            }],
            key: Some(DedupTag(format!("{LOST}{session}"))),
            ..Notice::default()
        });
    }
}
