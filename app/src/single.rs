//! One editor process for each profile (docs/develop/restore.md, "One editor"). The first start takes the lock
//! `<state>/windows/lock` and listens on a socket beside the hub's. A second start finds the lock taken: it gives its path
//! to the first one, which opens it, and ends. The lock is also what lets the one writer write the remembered places.
//!
//! The first start holds the door (a second lock, beside the socket) until it listens, so a start that finds the lock
//! taken always finds the socket too. Two starts at the same moment need no clock.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use runstav::editor::{CALL, CLOSED, Call, REFUSED, TAKEN};
use runstav::{path_text, paths};
use smidja::{How, TabId};

use crate::args::Args;
use crate::frame::{App, Changed, WindowAct};
use crate::inbox::Post;
use crate::link::Msg;
use crate::project::{Wanted, canonical};

/// How long a start waits for the editor that runs. An editor that hangs has the lock and says nothing, and no event tells
/// that, so this is a limit for a failure.
const ANSWERS_WITHIN: Duration = Duration::from_secs(5);

/// The longest call that is read.
const CALL_MOST: u64 = 64 << 10;

/// The folder of the remembered places and of the lock, under the state folder STATE.
pub fn folder(state: &Path) -> PathBuf {
    state.join("windows")
}

/// What a start is.
pub enum Start {
    /// This process is the editor.
    First(First),
    /// An editor runs already, and it has what this one was asked to open.
    Second(Second),
}

/// The one editor: its lock, and the socket on which other starts call. Its end lets both go. The socket's name stays, and
/// the next editor makes it again: a start asks there only while the lock is taken.
pub struct First {
    _lock: eitri::LockFile,
    listener: Option<UnixListener>,
    /// Its end ends the listening thread.
    stop: Option<UnixStream>,
}

/// A start whose path the running editor took.
pub struct Second {
    line: BufReader<UnixStream>,
    waits: bool,
}

/// What a second start calls.
struct Caller {
    call: Call,
    line: UnixStream,
}

/// The way that the thread of a start tells what it came to.
enum Stage {
    /// The folders are there: what comes now needs no answer of a slow disk.
    Ready,
    Is(Box<villa::Result<Start>>),
}

fn does_not_answer() -> villa::Error {
    villa::Error::unavailable("drgnx runs, but it does not answer.")
}

/// Become the one editor of ENV's profile, or give what ARGS ask to the one that runs. It waits for that one's answer at
/// most 5 seconds.
pub fn start(b: &saman::Blocking, env: &paths::Env, args: &Args) -> villa::Result<Start> {
    start_within(b, env, args, ANSWERS_WITHIN)
}

/// [`start`] with the limit WITHIN: for a test.
pub fn start_within(
    b: &saman::Blocking,
    env: &paths::Env,
    args: &Args,
    within: Duration,
) -> villa::Result<Start> {
    let (tx, rx) = mpsc::channel();
    let env = env.clone();
    let (path, wait) = (args.path.clone(), args.wait);
    // on a thread of its own, which a hung editor may keep: this process ends without it
    drop(saman::spawn_thread("app:one-editor", move |b| {
        let is = become_or_call(b, &env, path.as_deref(), wait, &tx);
        saman::delivered(tx.send(Stage::Is(Box::new(is))), "what this start is");
    })?);
    let ended = || villa::Error::internal("The look for a running editor ended with no answer.");
    match saman::recv(b, &rx).map_err(|_| ended())? {
        Stage::Is(is) => return *is,
        Stage::Ready => {}
    }
    match saman::recv_timeout(b, &rx, within) {
        Ok(Stage::Is(is)) => *is,
        Ok(Stage::Ready) | Err(RecvTimeoutError::Disconnected) => Err(ended()),
        Err(RecvTimeoutError::Timeout) => Err(does_not_answer()),
    }
}

/// The token that the desktop gave this process to bring a window to the front.
fn token() -> Option<String> {
    stig::var(stig::ACTIVATION_VAR).filter(|t| !t.is_empty())
}

fn become_or_call(
    b: &saman::Blocking,
    env: &paths::Env,
    path: Option<&Path>,
    wait: bool,
    tx: &Sender<Stage>,
) -> villa::Result<Start> {
    let dir = folder(&paths::state_dir(env));
    let socket = paths::editor_socket(b, env);
    let beside = socket
        .parent()
        .ok_or_else(|| villa::Error::internal("The editor's socket has no folder."))?;
    paths::private_dir(b, &dir)?;
    paths::private_dir(b, beside)?;
    let door = eitri::open_lock(b, &paths::lock_path(&socket), 0o600)?;
    let lock = eitri::open_lock(b, &dir.join("lock"), 0o600)?;
    saman::delivered(tx.send(Stage::Ready), "the folders of a start");
    door.lock()?;
    match lock.try_lock() {
        Ok(()) => return first(b, lock, &socket),
        Err(std::fs::TryLockError::WouldBlock) => {}
        Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
    }
    // the path is looked at here, so an error goes to this start's own terminal
    let path = path.map(|p| canonical(b, p)).transpose()?;
    let call = Call {
        call: CALL,
        folder: path.as_deref().is_some_and(|p| eitri::fs::is_dir(b, p)),
        path: path.map(path_text::encode),
        token: token(),
        wait,
    };
    match ask(b, &socket, &call)? {
        Some(line) => Ok(Start::Second(Second { line, waits: wait })),
        // it ended before it answered: the lock's end is the event, and then this one is the editor
        None => {
            lock.lock()?;
            first(b, lock, &socket)
        }
    }
}

/// LOCK is ours: listen on SOCKET. What an editor that was killed left there goes.
fn first(b: &saman::Blocking, lock: eitri::LockFile, socket: &Path) -> villa::Result<Start> {
    match eitri::fs::remove_file(b, socket) {
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    let listener = eitri::socket::listen_unix(b, socket)?;
    listener.set_nonblocking(true)?;
    Ok(Start::First(First {
        _lock: lock,
        listener: Some(listener),
        stop: None,
    }))
}

/// Give CALL to the editor that listens on SOCKET. None: it ended with no answer.
fn ask(
    b: &saman::Blocking,
    socket: &Path,
    call: &Call,
) -> villa::Result<Option<BufReader<UnixStream>>> {
    let mut line = match eitri::socket::connect_unix(b, socket) {
        Ok(line) => line,
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
            return Ok(None);
        }
        Err(e) => return Err(e.into()),
    };
    let text = serde_json::to_string(call)
        .map_err(|e| villa::Error::internal(format!("The call has no text: {e}")))?;
    if writeln!(line, "{text}").is_err() {
        return Ok(None);
    }
    let mut line = BufReader::new(line);
    match answer(&mut line).as_deref() {
        Some(TAKEN) => Ok(Some(line)),
        Some(_) => Err(villa::Error::unavailable(
            "An older drgnx is open. Close it first.",
        )),
        None => Ok(None),
    }
}

/// The next line of the editor that runs; none at its end.
fn answer(line: &mut BufReader<UnixStream>) -> Option<String> {
    let mut text = String::new();
    match line.read_line(&mut text) {
        Ok(n) if n > 0 => Some(text.trim_end().to_owned()),
        _ => None,
    }
}

impl Second {
    /// The end of this start: at once, or when the tab of its file closed.
    pub fn finish(mut self) -> villa::Result<ExitCode> {
        if self.waits && answer(&mut self.line).as_deref() != Some(CLOSED) {
            return Err(villa::Error::unavailable(
                "drgnx ended before the tab was closed.",
            ));
        }
        Ok(ExitCode::SUCCESS)
    }
}

impl First {
    /// Take the calls of other starts from now on; each one wakes the UI thread through POST.
    pub(crate) fn listen(&mut self, post: Post<Msg>) -> villa::Result<Calls> {
        let listener = self
            .listener
            .take()
            .ok_or_else(|| villa::Error::internal("The editor listens already."))?;
        let (stop, ended) = UnixStream::pair()?;
        ended.set_nonblocking(true)?;
        let (tx, rx) = mpsc::channel();
        drop(saman::spawn_thread("app:calls", move |_| {
            take_calls(&listener, &ended, &tx, &post);
        })?);
        self.stop = Some(stop);
        Ok(Calls {
            rx: Some(rx),
            ..Calls::default()
        })
    }
}

/// Take each call on LISTENER until the other end of ENDED goes.
fn take_calls(
    listener: &UnixListener,
    mut ended: &UnixStream,
    tx: &Sender<Caller>,
    post: &Post<Msg>,
) {
    loop {
        match listener.accept() {
            Ok((line, _)) => {
                let (tx, post) = (tx.clone(), post.clone());
                // a caller that says nothing holds its own thread, and stops no other one
                let read = saman::spawn_thread("app:call", move |_| read_call(line, &tx, &post));
                if let Err(e) = read {
                    tracing::warn!("a call was not read: {e}");
                }
                continue;
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {}
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => {
                tracing::warn!("no other start can call this editor any more: {e}");
                return;
            }
        }
        if matches!(ended.read(&mut [0u8; 1]), Ok(0)) {
            return;
        }
        if let Err(e) = saman::ui::wait_readable(&[listener.as_fd(), ended.as_fd()]) {
            tracing::warn!("no other start can call this editor any more: {e}");
            return;
        }
    }
}

/// Read one call from LINE. One of another version is answered here.
fn read_call(mut line: UnixStream, tx: &Sender<Caller>, post: &Post<Msg>) {
    let mut text = String::new();
    let read = line
        .set_nonblocking(false)
        .and_then(|()| BufReader::new((&line).take(CALL_MOST)).read_line(&mut text));
    if !matches!(read, Ok(n) if n > 0) {
        return;
    }
    match Call::parse(&text) {
        Some(call) => {
            if saman::delivered(tx.send(Caller { call, line }), "a call") {
                post.send(Msg::Called);
            }
        }
        None => say(&mut line, REFUSED),
    }
}

/// WORDS to a caller. One that is gone needs none.
fn say(line: &mut UnixStream, words: &str) {
    if let Err(e) = writeln!(line, "{words}") {
        tracing::debug!("a call has no answer: {e}");
    }
}

/// What a caller that stays waits for.
enum Until {
    /// The file that is asked to open: its tab is not there yet.
    Opened(u64, PathBuf),
    Tab(TabId),
    /// The end of the editor.
    End,
}

/// The calls of other starts, on the UI thread.
#[derive(Default)]
pub(crate) struct Calls {
    rx: Option<Receiver<Caller>>,
    /// The ones that wait for the open of the one before.
    next: VecDeque<Caller>,
    waits: Vec<(UnixStream, Until)>,
}

impl App {
    /// Take the calls of the other starts that FIRST hears.
    pub fn take_calls_of(&mut self, first: &mut First) -> villa::Result<()> {
        self.calls = first.listen(self.post.clone())?;
        Ok(())
    }

    /// The window that has the keyboard, else the one that had it last, else the first one. A command that is typed in
    /// a terminal finds the keyboard in no window of the editor.
    pub(crate) fn front(&self) -> Option<u64> {
        let active = skel::event::NHSHELL_STATE_ACTIVATED;
        // from the back: of equal ones the first wins
        self.windows
            .iter()
            .rev()
            .max_by_key(|(_, w)| (w.states & active != 0, w.had_keyboard))
            .map(|(id, _)| *id)
    }

    /// Do what the other starts asked, in their order, and tell the ones whose tab is closed. A path that needs a project
    /// waits for the open before it.
    pub(crate) fn run_calls(&mut self) -> Changed {
        if let Some(rx) = &self.calls.rx {
            self.calls.next.extend(rx.try_iter());
        }
        let mut out = Changed::Nothing;
        while let Some(window) = self.front() {
            let looks = |c: &Caller| {
                c.call.path.is_some() && (c.call.folder || self.root_at(window).is_none())
            };
            match self.calls.next.front() {
                Some(c) if looks(c) && self.opens.has(window) => break,
                None => break,
                Some(_) => {}
            }
            if let Some(caller) = self.calls.next.pop_front() {
                out = self.run_call(window, caller);
            }
        }
        self.end_waits();
        out
    }

    fn run_call(&mut self, window: u64, mut caller: Caller) -> Changed {
        let Call {
            path,
            folder,
            token,
            wait,
            ..
        } = caller.call;
        say(&mut caller.line, TAKEN);
        self.shell_act(window, WindowAct::Activate(token));
        let mut until = Until::End;
        let changed = match path.map(|p| PathBuf::from(path_text::decode(&p))) {
            None => Changed::Shell,
            Some(path) if folder => self.ask_open(window, "project.open", Wanted::Path(path)),
            Some(path) => {
                until = Until::Opened(window, path.clone());
                self.ask_file(window, &path)
            }
        };
        if wait {
            self.calls.waits.push((caller.line, until));
        }
        changed
    }

    /// Open the file PATH for the user in window WINDOW: a tab, and with no project its project too.
    pub(crate) fn ask_file(&mut self, window: u64, path: &Path) -> Changed {
        if self.root_at(window).is_none() {
            return self.ask_open(window, "file.open", Wanted::Path(path.to_path_buf()));
        }
        self.open_for_user(window, path, How::Pin)
            .unwrap_or_else(|e| self.command_failed("file.open", &e))
    }

    /// Each caller whose tab is closed hears it, once no file is being written: a program that waits reads its file then.
    fn end_waits(&mut self) {
        if self.calls.waits.is_empty() {
            return;
        }
        let saves = self.saves_pending() > 0;
        let waits = std::mem::take(&mut self.calls.waits);
        for (mut line, mut until) in waits {
            if let Until::Opened(window, path) = &until
                && !self.opens.has(*window)
                && let Ok(tab) = self.tab_showing(*window, path)
            {
                until = Until::Tab(tab);
            }
            let ends = match &until {
                Until::End => false,
                // the open failed, or the user cancelled it
                Until::Opened(window, _) => !self.opens.has(*window),
                Until::Tab(tab) => !self.has_tab(*tab),
            };
            if ends && !saves {
                say(&mut line, CLOSED);
            } else {
                self.calls.waits.push((line, until));
            }
        }
    }

    /// Whether a window has the tab TAB.
    fn has_tab(&mut self, tab: TabId) -> bool {
        let snap = self.workbench.snapshot(&mut self.engine);
        snap.parts().tabs.contains_key(&tab)
    }

    /// The editor ends, and its tabs with it: each caller that waits hears it. With a file that is still written none does:
    /// its line ends, which is an error there.
    pub(crate) fn end_calls(&mut self) {
        let saves = self.saves_pending() > 0;
        for (mut line, _) in std::mem::take(&mut self.calls.waits) {
            if !saves {
                say(&mut line, CLOSED);
            }
        }
    }
}
