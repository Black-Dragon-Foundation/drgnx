//! The threads of the extensions. Each extension has its own, started at its first call: the thread makes the
//! extension's [`Editor`] and its host, runs `init`, and then runs the calls of its inbox one at a time. A caller never
//! waits for an extension: a full inbox says `busy`. Each call that is taken is reported once, with its [`Outcome`],
//! whatever ends the call, the extension, its thread or the fleet. One WebAssembly engine is for all of them.
//!
//! An extension ends at [`Fleet::stop`], when the editor turns it off, when its host does not load, at a panic on its
//! thread and at [`Fleet::end`]. Then its inbox takes no call, what waits in it is dropped, and its thread takes away
//! what it holds in the editor and ends. Nothing here looks at a clock or looks again: the thread sleeps until a call
//! or an end wakes it.

use std::collections::{BTreeMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use bod::Origin;
use saman::owner::ThreadEnd;
use saman::tree::End;
use wasmtime::Engine;
use wasmtime::component::{Component, Linker};

use crate::editor::{Editor, kind};
use crate::generated::drgnx_api_v0_2_0::types::{Error, ErrorKind};
use crate::luau::{LuauHost, script_error};
use crate::wasm::{self, EpochClock, Guest};
use crate::{Asked, Ends, Limits, Stop};

/// The memory that all extensions together may hold, in bytes. Nothing counts it across extensions yet.
pub const BUDGET_BYTES: usize = 96 << 20;

/// The calls that may wait for one extension.
pub const MAX_QUEUED: usize = 64;

/// What an extension is made of.
#[derive(Clone)]
pub enum Source {
    Luau(String),
    Wasm(Component),
}

/// What makes the [`Editor`] of one extension, on its thread.
pub type Editors = Arc<dyn Fn(&str) -> Arc<Mutex<Editor>> + Send + Sync>;

/// How a call that the fleet took ended.
#[derive(Clone, PartialEq, Debug)]
pub enum Outcome {
    /// The command ran and succeeded.
    Ran,
    /// The command began to run and did not succeed.
    Failed(ErrorKind),
    /// The command never ran.
    Dropped(ErrorKind),
}

/// The end of one call that the fleet took.
#[derive(Clone, Debug)]
pub struct Done {
    pub extension: String,
    /// The number that [`Fleet::post`] gave the call.
    pub ticket: u64,
    pub outcome: Outcome,
    /// Why, when the host can say more than the kind.
    pub detail: Option<String>,
}

/// Where the fleet reports each [`Done`], on the thread that ended the call: it must not block or call the fleet.
pub type Reports = Arc<dyn Fn(Done) + Send + Sync>;

/// Why an inbox takes no more calls.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Why {
    /// Stopped, or turned off.
    Off,
    /// A panic on its thread.
    Crashed,
    /// Its host did not load.
    Broken,
    /// The fleet ended.
    Ended,
}

impl Why {
    fn answer(self) -> ErrorKind {
        match self {
            Why::Off => ErrorKind::Refused,
            Why::Crashed => ErrorKind::Internal,
            Why::Broken => ErrorKind::Invalid,
            Why::Ended => ErrorKind::Unavailable,
        }
    }
}

struct Posted {
    ticket: u64,
    asked: Asked,
    command: String,
}

/// The calls of one extension: the one place that says what waits, what runs and whether more are taken. Who takes a
/// ticket out of it (of `waiting` or of `running`) reports it, so each is reported once.
#[derive(Default)]
struct Calls {
    waiting: VecDeque<Posted>,
    running: Option<u64>,
    closed: Option<Why>,
    /// The extension's flag, from the time its thread has its editor.
    stop: Option<Stop>,
    last_ticket: u64,
}

impl Calls {
    fn post(&mut self, asked: Asked, command: &str) -> Result<u64, ErrorKind> {
        if let Some(why) = self.closed {
            return Err(why.answer());
        }
        if self.waiting.len() >= MAX_QUEUED {
            return Err(ErrorKind::Busy);
        }
        self.last_ticket += 1;
        self.waiting.push_back(Posted {
            ticket: self.last_ticket,
            asked,
            command: command.to_string(),
        });
        Ok(self.last_ticket)
    }

    /// Takes back the call that was posted last: no thread came for it.
    fn unpost(&mut self) {
        self.waiting.pop_back();
    }

    /// The editor turned the extension off, not through the fleet.
    fn turned_off(&self) -> bool {
        self.stop.as_ref().is_some_and(Stop::stopped)
    }

    /// No more calls, for WHY (the first reason stays); a call that runs is told to end. Gives what waited.
    fn close(&mut self, why: Why) -> Vec<Posted> {
        if self.closed.is_some() {
            return Vec::new();
        }
        self.closed = Some(why);
        if let Some(stop) = &self.stop {
            stop.stop();
        }
        self.waiting.drain(..).collect()
    }

    fn flag(&mut self, stop: Stop) {
        if self.closed.is_some() {
            stop.stop();
        }
        self.stop = Some(stop);
    }

    fn take(&mut self) -> Option<Posted> {
        let call = self.waiting.pop_front()?;
        self.running = Some(call.ticket);
        Some(call)
    }

    /// The ticket of the call that runs, for who reports it.
    fn finish(&mut self) -> Option<u64> {
        self.running.take()
    }
}

/// What the fleet and one extension's thread share.
struct Inbox {
    name: String,
    reports: Reports,
    calls: Mutex<Calls>,
    /// Wakes the thread: a call came, or the inbox closed.
    changed: Condvar,
}

impl Inbox {
    fn report(&self, ticket: u64, outcome: Outcome, detail: Option<String>) {
        (self.reports)(Done {
            extension: self.name.clone(),
            ticket,
            outcome,
            detail,
        });
    }

    /// Wakes the thread and reports the calls that a close dropped. Called with no lock held.
    fn closed(&self, dropped: Vec<Posted>, why: Why, detail: Option<&str>) {
        self.changed.notify_all();
        for call in dropped {
            self.report(
                call.ticket,
                Outcome::Dropped(why.answer()),
                detail.map(ToString::to_string),
            );
        }
    }

    fn close(&self, why: Why, detail: Option<&str>) {
        let dropped = saman::lock(&self.calls).close(why);
        self.closed(dropped, why, detail);
    }

    /// The next call, waited for; none: the inbox is closed.
    fn next(&self) -> Option<Posted> {
        let mut calls = self
            .changed
            .wait_while(saman::lock(&self.calls), |c| {
                c.waiting.is_empty() && c.closed.is_none()
            })
            .unwrap_or_else(PoisonError::into_inner);
        calls.take()
    }
}

/// What every thread makes its host from.
#[derive(Clone)]
struct Kit {
    engine: Engine,
    linker: Arc<Linker<wasm::State<Editor>>>,
    clock: EpochClock,
    editors: Editors,
}

enum Host {
    Luau(Box<LuauHost>, mlua::Table),
    Wasm(Box<Guest<Editor>>),
}

impl Host {
    /// The host of SOURCE, its `init` run.
    fn load(
        kit: &Kit,
        editor: &Arc<Mutex<Editor>>,
        name: &str,
        source: &Source,
    ) -> villa::Result<Host> {
        let itself = || Origin::Extension(name.to_string());
        match source {
            Source::Luau(script) => {
                let host = LuauHost::new(editor, name, Limits::DEFAULT)?;
                let ext = host.load(itself(), name, script)?;
                if ext.contains_key("init").map_err(script_error)? {
                    host.init(itself(), &ext)?;
                }
                Ok(Host::Luau(Box::new(host), ext))
            }
            Source::Wasm(component) => {
                let mut guest = Guest::instantiate(
                    &kit.engine,
                    &kit.linker,
                    component,
                    editor,
                    name,
                    Limits::DEFAULT,
                    &kit.clock,
                )?;
                guest.init(itself())?;
                Ok(Host::Wasm(Box::new(guest)))
            }
        }
    }

    fn run(&mut self, asked: Asked, command: &str) -> villa::Result<Result<(), Error>> {
        match self {
            Host::Luau(host, ext) => host.run(asked, ext, command, ""),
            Host::Wasm(guest) => guest.run(asked, command, ""),
        }
    }
}

/// The thread's work, until the inbox closes. EDITOR gets the editor, for what is taken away afterwards.
fn serve(kit: &Kit, inbox: &Inbox, source: &Source, editor: &mut Option<Arc<Mutex<Editor>>>) {
    let editor = editor.insert((kit.editors)(&inbox.name));
    let stop = saman::lock(editor).stop_of(&inbox.name);
    saman::lock(&inbox.calls).flag(stop.clone());
    if stop.stopped() {
        inbox.close(Why::Off, None);
        return;
    }
    let mut host = match Host::load(kit, editor, &inbox.name, source) {
        Ok(host) => host,
        Err(e) => {
            inbox.close(Why::Broken, Some(e.detail().unwrap_or(e.message())));
            return;
        }
    };
    while let Some(call) = inbox.next() {
        let (mut outcome, detail) = match host.run(call.asked, &call.command) {
            Ok(Ok(())) => (Outcome::Ran, None),
            Ok(Err(e)) => (Outcome::Failed(e.kind), Some(e.message)),
            Err(e) => (
                Outcome::Failed(kind(e.kind())),
                Some(e.detail().unwrap_or(e.message()).to_string()),
            ),
        };
        // one hold: who reads the report finds the inbox closed already, when this call turned the extension off
        let (ticket, dropped) = {
            let mut calls = saman::lock(&inbox.calls);
            if let (Some(why), Outcome::Failed(_)) = (calls.closed, &outcome) {
                outcome = Outcome::Failed(why.answer());
            }
            let ticket = calls.finish();
            let dropped = if stop.stopped() {
                calls.close(Why::Off)
            } else {
                Vec::new()
            };
            (ticket, dropped)
        };
        if let Some(ticket) = ticket {
            inbox.report(ticket, outcome, detail);
        }
        inbox.closed(dropped, Why::Off, None);
    }
}

/// The body of one extension's thread.
fn run_thread(kit: &Kit, inbox: &Inbox, source: &Source) {
    let mut editor = None;
    let served = catch_unwind(AssertUnwindSafe(|| {
        serve(kit, inbox, source, &mut editor);
    }));
    if served.is_err() {
        let (ticket, dropped) = {
            let mut calls = saman::lock(&inbox.calls);
            (calls.finish(), calls.close(Why::Crashed))
        };
        if let Some(ticket) = ticket {
            inbox.report(ticket, Outcome::Failed(Why::Crashed.answer()), None);
        }
        inbox.closed(dropped, Why::Crashed, None);
    }
    // an extension with no thread has no command, key or question
    if let Some(editor) = editor {
        saman::lock(&editor).end(&inbox.name);
    }
}

struct Member {
    inbox: Arc<Inbox>,
    source: Source,
    thread: Option<ThreadEnd>,
}

#[derive(Default)]
struct Members {
    ended: bool,
    by_name: BTreeMap<String, Member>,
}

/// The extensions that are loaded. Its owner ends it with [`Fleet::end`].
pub struct Fleet {
    kit: Kit,
    reports: Reports,
    members: Mutex<Members>,
}

impl Fleet {
    /// A fleet whose components' deadlines run on EXECUTOR.
    pub fn new(
        executor: &saman::Executor,
        editors: Editors,
        reports: Reports,
    ) -> villa::Result<Fleet> {
        let engine = wasm::engine()?;
        Ok(Fleet {
            kit: Kit {
                linker: Arc::new(wasm::linker(&engine)?),
                clock: wasm::ticker(executor, engine.clone()),
                engine,
                editors,
            },
            reports,
            members: Mutex::new(Members::default()),
        })
    }

    /// The engine of every WebAssembly extension.
    pub fn engine(&self) -> &Engine {
        &self.kit.engine
    }

    /// Loads EXTENSION: no thread and no state yet.
    pub fn add(&self, extension: &str, source: Source) -> villa::Result<()> {
        crate::valid_extension_name(extension)?;
        let mut members = saman::lock(&self.members);
        if members.ended {
            return Err(villa::Error::unavailable("The extensions have ended."));
        }
        if members.by_name.contains_key(extension) {
            return Err(villa::Error::invalid("The extension is loaded already.")
                .with_detail(extension.to_string()));
        }
        let inbox = Arc::new(Inbox {
            name: extension.to_string(),
            reports: Arc::clone(&self.reports),
            calls: Mutex::default(),
            changed: Condvar::new(),
        });
        let member = Member {
            inbox,
            source,
            thread: None,
        };
        members.by_name.insert(extension.to_string(), member);
        Ok(())
    }

    /// Puts the run of COMMAND in the inbox of EXTENSION and gives its ticket; its end comes as a [`Done`]. An error:
    /// the call was not taken, and no [`Done`] comes. It never waits for an extension.
    pub fn post(&self, extension: &str, asked: Asked, command: &str) -> Result<u64, ErrorKind> {
        let mut members = saman::lock(&self.members);
        if members.ended {
            return Err(ErrorKind::Unavailable);
        }
        let member = members
            .by_name
            .get_mut(extension)
            .ok_or(ErrorKind::NotFound)?;
        let inbox = Arc::clone(&member.inbox);
        let (mut taken, dropped) = {
            let mut calls = saman::lock(&inbox.calls);
            let dropped = if calls.turned_off() {
                calls.close(Why::Off)
            } else {
                Vec::new()
            };
            (calls.post(asked, command), dropped)
        };
        if taken.is_ok() && member.thread.is_none() {
            match self.start(&inbox, member.source.clone()) {
                Ok(thread) => member.thread = Some(thread),
                Err(_) => {
                    saman::lock(&inbox.calls).unpost();
                    taken = Err(ErrorKind::Unavailable);
                }
            }
        }
        drop(members);
        inbox.closed(dropped, Why::Off, None);
        taken
    }

    fn start(&self, inbox: &Arc<Inbox>, source: Source) -> villa::Result<ThreadEnd> {
        let (kit, mine, asked) = (self.kit.clone(), Arc::clone(inbox), Arc::clone(inbox));
        ThreadEnd::start(
            &format!("ext-{}", inbox.name),
            move || asked.close(Why::Ended, None),
            move |_b| run_thread(&kit, &mine, &source),
        )
    }

    /// Turns EXTENSION off: what waits is dropped, and what runs is told to end. It never waits.
    pub fn stop(&self, extension: &str) {
        let inbox = saman::lock(&self.members)
            .by_name
            .get(extension)
            .map(|m| Arc::clone(&m.inbox));
        if let Some(inbox) = inbox {
            inbox.close(Why::Off, None);
        }
    }

    /// The extensions that have a thread.
    pub fn started(&self) -> usize {
        saman::lock(&self.members)
            .by_name
            .values()
            .filter(|m| m.thread.as_ref().is_some_and(|t| !t.ended()))
            .count()
    }

    /// Ends the fleet: no call is taken, what waits is dropped, what runs is told to end, and each thread is waited for,
    /// WITHIN in all. A thread that does not end is left, its call is reported as failed, and its extension's name is
    /// given. A second end finds nothing.
    pub fn end(&self, _b: &saman::Blocking, within: Duration) -> Vec<String> {
        let threads: Vec<(Arc<Inbox>, Option<ThreadEnd>)> = {
            let mut members = saman::lock(&self.members);
            members.ended = true;
            members
                .by_name
                .values_mut()
                .map(|m| (Arc::clone(&m.inbox), m.thread.take()))
                .collect()
        };
        // all are told first: they end at the same time
        for (inbox, _) in &threads {
            inbox.close(Why::Ended, None);
        }
        let until = stund::now() + within;
        let mut left = Vec::new();
        for (inbox, thread) in threads {
            let Some(mut thread) = thread else { continue };
            if let End::Stuck { .. } = thread.end(until.saturating_sub(stund::now())) {
                let ticket = saman::lock(&inbox.calls).finish();
                if let Some(ticket) = ticket {
                    inbox.report(ticket, Outcome::Failed(Why::Ended.answer()), None);
                }
                left.push(inbox.name.clone());
            }
        }
        left
    }
}
