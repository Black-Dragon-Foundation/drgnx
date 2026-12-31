//! Support for the app's tests: drawing a frame the way the run loop does, and the user's door (a key or a pointer
//! event in through `App::step`, then what the run loop does after a step).

use drgnx::chooser::Request;
use drgnx::frame::{App, Changed, WindowAct};
use drgnx::paste::{Clip, Pasted};
use drgnx::run::Targets;
use drgnx::turn::Desktop;
use glitnir::geom::Rect;
use glitnir::pool::{Leases, Memory, Pool, Refused};
use lykill::KeyEvent;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak, mpsc};

use skel::event::{
    ConfigureEv, NHSHELL_BUTTON_PRESSED, PointerEv, Record, ScrollEv, SelectionEv, ShellEvent,
    TextEv,
};
use skel::ime::Cause;

pub mod live;
/// The buffers of a test's windows, in plain memory, and the compositor that has them: it gives back all of them early (the
/// newest too), or keeps the one on the screen, or one more, in turns.
#[derive(Default)]
pub struct Buffers {
    pools: BTreeMap<u64, Pool>,
    /// What the compositor has of each window, oldest first.
    held: BTreeMap<u64, Vec<usize>>,
    shown: usize,
    /// The ages of the targets so far.
    pub ages: BTreeSet<u32>,
}

impl Buffers {
    /// The picture of LEASES is on the screen; DAMAGE changed in it.
    #[track_caller]
    pub fn show(&mut self, window: u64, leases: Leases, damage: &[Rect]) {
        let pool = self.pools.get_mut(&window).expect("a window with buffers");
        let shown = pool.commit(leases, damage).expect("the target is open");
        let held = self.held.entry(window).or_default();
        held.push(shown.id);
        let keep = [1, 0, 2, 2, 1][self.shown % 5];
        self.shown += 1;
        while held.len() > keep {
            pool.released(held.remove(0));
        }
    }

    /// WINDOW is closed.
    pub fn close(&mut self, window: u64) {
        self.pools.remove(&window);
        self.held.remove(&window);
    }
}

impl Targets for Buffers {
    fn target(&mut self, window: u64, (w, h): (i32, i32)) -> villa::Result<Option<Leases>> {
        let pool = self.pools.entry(window).or_default();
        let begun = pool.begin((w, h), 0, |_| {
            Ok::<Memory, villa::Error>(Memory::plain(w, h))
        });
        match begun {
            Ok(leases) => {
                self.ages.insert(leases.age());
                Ok(Some(leases))
            }
            Err(Refused::Busy) => Ok(None),
            Err(e) => Err(villa::Error::refused(format!("{e:?}"))),
        }
    }

    fn give_back(&mut self, window: u64, leases: Leases) {
        if let Some(pool) = self.pools.get_mut(&window) {
            pool.give_back(leases);
        }
    }
}

impl Buffers {
    /// The leases of the next picture of WINDOW, for a test in which a buffer is free.
    #[track_caller]
    pub fn next(&mut self, window: u64, size: (i32, i32)) -> Leases {
        self.target(window, size)
            .expect("no picture is open")
            .expect("a buffer is free")
    }
}

/// The leases of the first picture of a window of SIZE that shows no other.
pub fn leases(size: (i32, i32)) -> Leases {
    Buffers::default().next(0, size)
}

/// Window ID is configured to SIZE (logical px), as the compositor does at its first configure: it asks for a frame.
pub fn configure(app: &mut App, id: u64, size: (i32, i32)) {
    let ev = ConfigureEv {
        w: size.0,
        h: size.1,
        states: 0,
        serial: 1,
    };
    let changed = app
        .step(Record::new(ShellEvent::Configure(ev), id, 0))
        .expect("the configure");
    assert!(changed.redraws(), "a configure asks for a frame");
}

/// Every frame that is due now, each shown at once ([`shown`] answers in the same call, as the compositor does). The window
/// must not wait for an earlier frame: [`App::commit`] draws nothing then, and a test that built on that would read a
/// window that was never built again. It fails here, in words, instead. [`App::commit`] draws one window a call,
/// whichever changed: each frame drawn on the way is shown too, for its own window.
pub fn draw(app: &mut App, b: &saman::Blocking, id: u64) -> bool {
    assert!(
        !app.frame_in_flight(id),
        "window {id} still waits for its last frame: call `shown` (use `draw` for every frame of the test)"
    );
    // until no frame is left: showing one may ask for the next
    let mut drawn = false;
    while let Some(frame) = app.commit(b) {
        shown(app, frame.window);
        drawn |= frame.window == id;
    }
    drawn
}

/// Window ID's submitted frame is committed and its frame callback came, as the run loop and the shell answer.
pub fn shown(app: &mut App, id: u64) -> Changed {
    app.committed(id, true);
    app.step(Record::new(ShellEvent::FrameReady, id, 0))
        .expect("the frame callback")
}

/// What the tests' desktop was asked, on this test's thread.
#[derive(Default)]
struct Asked {
    acts: Vec<(u64, WindowAct)>,
    titles: Vec<(u64, String)>,
    asked: Vec<Request>,
    copy_fails: bool,
    /// The text on the clipboard, whether it has the mark of a secret, and whether the app put it there.
    clip: Option<String>,
    secret: bool,
    ours: bool,
    /// The next pastes ask a program that has not given its text yet.
    slow: std::collections::VecDeque<(mpsc::Receiver<villa::Result<String>>, Arc<()>)>,
    /// The input method's texts the app has not taken, by their ids; the last id given out.
    composed: Vec<(u32, String)>,
    named: u32,
    /// What the app told the input method, in order.
    told: Vec<Told>,
    /// Each window's number of fields that were turned on, as the shell counts them.
    fields: std::collections::BTreeMap<u64, u32>,
}

thread_local! {
    static ASKED: RefCell<Asked> = RefCell::default();
}

struct Recording;

impl Desktop for Recording {
    fn act(&mut self, window: u64, act: &WindowAct) -> villa::Result<()> {
        ASKED.with_borrow_mut(|r| r.acts.push((window, act.clone())));
        if matches!(act, WindowAct::Copy(_) | WindowAct::CopyText { .. })
            && ASKED.with_borrow(|r| r.copy_fails)
        {
            return Err(villa::Error::refused("the clipboard is taken"));
        }
        match act {
            WindowAct::Copy(text) => put_on_clipboard(text, false, true),
            WindowAct::CopyText { text, secret } => put_on_clipboard(text, *secret, true),
            WindowAct::Uncopy if self.owns_clipboard() => {
                ASKED.with_borrow_mut(|r| (r.clip, r.ours) = (None, false));
            }
            _ => {}
        }
        Ok(())
    }

    fn set_title(&mut self, window: u64, title: &str) -> villa::Result<()> {
        ASKED.with_borrow_mut(|r| r.titles.push((window, title.to_owned())));
        Ok(())
    }

    /// A second window has the number 100, the next one 101.
    fn new_window(&mut self, _size: (i32, i32), _title: &str) -> villa::Result<(u64, u32)> {
        thread_local!(static MADE: std::cell::Cell<u64> = const { std::cell::Cell::new(100) });
        let id = MADE.get();
        MADE.set(id + 1);
        Ok((id, 120))
    }

    fn paste(&mut self) -> villa::Result<Option<Pasted>> {
        ASKED.with_borrow_mut(|r| {
            if r.copy_fails {
                return Err(villa::Error::refused("the clipboard is taken"));
            }
            if let Some((text, stop)) = r.slow.pop_front() {
                return Ok(Some(Pasted {
                    clip: Clip::Later {
                        read: Box::new(move |b| {
                            let gone = || Err(villa::Error::unavailable("its program closed"));
                            saman::recv(b, &text).unwrap_or_else(|_| gone())
                        }),
                        stop: Box::new(stop),
                    },
                    secret: false,
                    ours: false,
                }));
            }
            Ok(r.clip.clone().map(|text| Pasted {
                clip: Clip::Now(text),
                secret: r.secret,
                ours: r.ours,
            }))
        })
    }

    fn owns_clipboard(&mut self) -> bool {
        ASKED.with_borrow(|r| r.ours)
    }

    fn choose(&mut self, request: Request) {
        ASKED.with_borrow_mut(|r| r.asked.push(request));
    }

    fn text(&mut self, id: u32) -> Option<String> {
        ASKED.with_borrow_mut(|r| {
            let at = r.composed.iter().position(|c| c.0 == id)?;
            Some(r.composed.remove(at).1)
        })
    }

    fn text_input(&mut self, window: u64, on: bool) -> u32 {
        ASKED.with_borrow_mut(|r| {
            r.told.push(Told::On(window, on));
            let fields = r.fields.entry(window).or_default();
            *fields += u32::from(on);
            *fields
        })
    }

    fn text_surrounding(&mut self, window: u64, text: &str, cause: Cause) {
        ASKED.with_borrow_mut(|r| r.told.push(Told::Text(window, text.to_owned(), cause)));
    }

    fn text_cursor(&mut self, window: u64, rect: [i32; 4]) {
        ASKED.with_borrow_mut(|r| r.told.push(Told::Caret(window, rect)));
    }
}

/// An input method's TEXT in window ID, a preedit or (COMMIT) a commit, in through `App::step` as the shell's record;
/// then the turn.
pub fn compose(app: &mut App, b: &saman::Blocking, id: u64, commit: bool, text: &str) {
    compose_in(app, b, (id, field(id)), commit, text);
}

/// The number of window ID's newest field.
pub fn field(id: u64) -> u32 {
    ASKED.with_borrow(|r| r.fields.get(&id).copied().unwrap_or(0))
}

/// [`compose`] for window and field number AT: a record that the shell posted under that field.
pub fn compose_in(app: &mut App, b: &saman::Blocking, at: (u64, u32), commit: bool, text: &str) {
    let (id, enable) = at;
    let named = ASKED.with_borrow_mut(|r| {
        r.named += 1;
        r.composed.push((r.named, text.to_owned()));
        r.named
    });
    let ev = TextEv {
        id: named,
        len: u32::try_from(text.len()).expect("a short text"),
        cursor_begin: i32::try_from(text.len()).expect("a short text"),
        cursor_end: i32::try_from(text.len()).expect("a short text"),
        enable,
        ..TextEv::default()
    };
    let event = if commit {
        ShellEvent::CommitText(ev)
    } else {
        ShellEvent::Preedit(ev)
    };
    app.step(Record::new(event, id, 0))
        .expect("the input method's text");
    turn(app, b, id);
}

/// One thing the app told the input method of a window.
#[derive(Clone, PartialEq, Debug)]
pub enum Told {
    On(u64, bool),
    Text(u64, String, Cause),
    Caret(u64, [i32; 4]),
}

/// What the app told the input method since the last call of this or of [`text_inputs`].
pub fn told() -> Vec<Told> {
    ASKED.with_borrow_mut(|r| std::mem::take(&mut r.told))
}

/// Where an input method may compose, as the app said it since the last call.
pub fn text_inputs() -> Vec<(u64, bool)> {
    told()
        .into_iter()
        .filter_map(|t| match t {
            Told::On(w, on) => Some((w, on)),
            _ => None,
        })
        .collect()
}

/// An input method deletes BEFORE and AFTER bytes around the cursor of window ID's field, in through `App::step`; then
/// the turn.
pub fn delete_surrounding(app: &mut App, b: &saman::Blocking, id: u64, before: u32, after: u32) {
    let ev = TextEv {
        before,
        after,
        enable: field(id),
        ..TextEv::default()
    };
    app.step(Record::new(ShellEvent::DeleteSurrounding(ev), id, 0))
        .expect("the delete");
    turn(app, b, id);
}

/// What the desktop was asked to do with windows and the clipboard since the last call.
pub fn acts() -> Vec<(u64, WindowAct)> {
    ASKED.with_borrow_mut(|r| std::mem::take(&mut r.acts))
}

/// The titles that the desktop got since the last call, each with its window.
pub fn titles() -> Vec<(u64, String)> {
    ASKED.with_borrow_mut(|r| std::mem::take(&mut r.titles))
}

/// From now on the clipboard takes nothing (this test's thread).
pub fn break_clipboard() {
    ASKED.with_borrow_mut(|r| r.copy_fails = true);
}

/// Another program puts TEXT on the clipboard.
pub fn set_clipboard(text: &str) {
    put_on_clipboard(text, false, false);
}

/// Another program puts TEXT on the clipboard, with the mark of a secret.
pub fn set_secret_clipboard(text: &str) {
    put_on_clipboard(text, true, false);
}

fn put_on_clipboard(text: &str, secret: bool, ours: bool) {
    ASKED.with_borrow_mut(|r| {
        r.clip = Some(text.to_owned());
        (r.secret, r.ours) = (secret, ours);
    });
}

/// A program that the next paste asks, and that gives its text when the test sends it.
pub struct SlowClip {
    pub give: mpsc::Sender<villa::Result<String>>,
    asked: Weak<()>,
}

impl SlowClip {
    /// Whether a paste still waits for the text.
    pub fn wanted(&self) -> bool {
        self.asked.strong_count() > 0
    }
}

/// The clipboard has another offer, which does not say what it is: a new copy, or the old one again because a window got
/// the keyboard. Then the turn of window ID.
pub fn offer(app: &mut App, b: &saman::Blocking, id: u64) {
    let ev = SelectionEv {
        kind: skel::api::NHSHELL_SEL_CLIPBOARD,
    };
    app.step(Record::new(ShellEvent::Selection(ev), 0, 0))
        .expect("the offer");
    turn(app, b, id);
}

/// What is on the clipboard, and whether it has the mark of a secret.
pub fn clipboard() -> Option<(String, bool)> {
    ASKED.with_borrow(|r| r.clip.clone().map(|text| (text, r.secret)))
}

/// The next paste (after the ones that were made slow before) waits for its text.
pub fn slow_clipboard() -> SlowClip {
    let (give, text) = mpsc::channel();
    let stop = Arc::new(());
    let asked = Arc::downgrade(&stop);
    ASKED.with_borrow_mut(|r| {
        r.slow.push_back((text, stop));
        r.ours = false;
    });
    SlowClip { give, asked }
}

/// The oldest file chooser request the desktop got and no test took.
pub fn chooser() -> Option<Request> {
    ASKED.with_borrow_mut(|r| (!r.asked.is_empty()).then(|| r.asked.remove(0)))
}

/// The turn after the events, as the run loop runs it ([`App::turn`]), with no frame: a test that looks at the frames.
pub fn turn_only(app: &mut App, b: &saman::Blocking) -> Changed {
    app.turn(b, &mut Recording).expect("the turn")
}

/// The turn after the events, as the run loop runs it ([`App::turn`]), and the frame.
pub fn turn(app: &mut App, b: &saman::Blocking, id: u64) -> Changed {
    let got = app.turn(b, &mut Recording).expect("the turn");
    draw(app, b, id);
    got
}

/// The user's click on a part that runs ID, with its object: what a click does, then the turn.
pub fn press(
    app: &mut App,
    b: &saman::Blocking,
    id: u64,
    command: &str,
    arg: Option<tafl::AnyObj>,
) -> Changed {
    app.press(id, command, arg);
    turn(app, b, id)
}

/// The user presses EV in window ID, and the turn runs. The key waits for the turn as `App::step` makes it wait (the
/// shell's raw key is read by lykill only).
/// The user sees the screen before he presses, so the frames that are due are shown first (a test of a key that comes
/// sooner queues it and runs the turn).
pub fn key(app: &mut App, b: &saman::Blocking, id: u64, ev: KeyEvent) -> Changed {
    if !app.frame_in_flight(id) {
        draw(app, b, id);
    }
    app.queue_key(id, ev);
    turn(app, b, id)
}

/// The compositor says that window ID is closed.
pub fn step_close(app: &mut App, id: u64) -> Changed {
    app.step(Record::new(ShellEvent::Close, id, 0))
        .expect("the close")
}

/// The user types TEXT, one key at a time.
pub fn type_keys(app: &mut App, b: &saman::Blocking, id: u64, text: &str) {
    for c in text.chars() {
        key(app, b, id, KeyEvent::ch(c));
    }
}

/// The middle of the first block of window ID whose text is TEXT.
pub fn middle(app: &mut App, id: u64, text: &str) -> (f32, f32) {
    let boxes = app.window_boxes(id);
    let r = boxes
        .iter()
        .find(|x| x.text == text)
        .unwrap_or_else(|| panic!("no block says {text}: {}", app.window_text(id)))
        .rect;
    (r.x.0 + r.w.0 / 2.0, r.y.0 + r.h.0 / 2.0)
}

/// The left button goes down at FROM and up at TO (device px, as the shell says them) in window ID, and the turn runs.
pub fn drag(app: &mut App, b: &saman::Blocking, id: u64, from: (f32, f32), to: (f32, f32)) {
    let at = |p: (f32, f32), state: u32| PointerEv {
        x: f64::from(p.0),
        y: f64::from(p.1),
        button: 0x110,
        state,
    };
    for event in [
        ShellEvent::PointerMotion(at(from, 0)),
        ShellEvent::Button(at(from, NHSHELL_BUTTON_PRESSED)),
        ShellEvent::PointerMotion(at(to, 0)),
        ShellEvent::Button(at(to, 0)),
    ] {
        app.step(Record::new(event, id, 0)).expect("the pointer");
    }
    turn(app, b, id);
}

/// The wheel for a test of where things are after it: a notch moves five lines at once, with no glide.
pub fn jumping_wheel(app: &App, b: &saman::Blocking) {
    for (key, value) in [
        ("ui.scroll.wheel-lines", serde_json::json!(5)),
        ("ui.scroll.glide", serde_json::json!(false)),
    ] {
        app.settings()
            .set_override(b, key, value, None, "test")
            .expect("the wheel's setting");
    }
}

/// The pointer is at AT (device px) in window ID and the wheel turns: DY precise pixels, or V120 wheel steps; then the turn.
pub fn wheel(app: &mut App, b: &saman::Blocking, id: u64, at: (f32, f32), dy: f64, v120y: i32) {
    if v120y != 0 {
        jumping_wheel(app, b);
    }
    let ev = PointerEv {
        x: f64::from(at.0),
        y: f64::from(at.1),
        button: 0,
        state: 0,
    };
    app.step(Record::new(ShellEvent::PointerMotion(ev), id, 0))
        .expect("the move");
    let scroll = ScrollEv {
        dy,
        v120y,
        ..ScrollEv::default()
    };
    app.step(Record::new(ShellEvent::Scroll(scroll), id, 0))
        .expect("the wheel");
    turn(app, b, id);
}

/// The user clicks the left button at AT (device px) in window ID, and the turn runs. The answer is the release's.
pub fn click(app: &mut App, b: &saman::Blocking, id: u64, at: (f32, f32)) -> Changed {
    let mut got = Changed::Nothing;
    let mut ev = PointerEv {
        x: f64::from(at.0),
        y: f64::from(at.1),
        button: 0x110,
        state: NHSHELL_BUTTON_PRESSED,
    };
    app.step(Record::new(ShellEvent::PointerMotion(ev), id, 0))
        .expect("the move");
    for state in [NHSHELL_BUTTON_PRESSED, 0] {
        ev.state = state;
        got = app
            .step(Record::new(ShellEvent::Button(ev), id, 0))
            .expect("the button");
    }
    turn(app, b, id);
    got
}

/// Runs STEP with the file calls on PATH held, and says whether this thread made one, wherever it stands among the calls
/// of the others: they all stay held until STEP has returned, so a call of this thread stops it. STEP must not wait for
/// another thread (a STEP that does ends at the bound and counts as a call). One held path at a time in a process.
pub fn calls_here(b: &saman::Blocking, path: &std::path::Path, step: impl FnOnce()) -> bool {
    let gate = std::sync::Arc::new(eitri::fs::disk::slow(path));
    let here = std::thread::current().id();
    let done = std::sync::Arc::new(AtomicBool::new(false));
    let (at, ended) = (gate.clone(), done.clone());
    let watcher = saman::spawn_thread("test:watch", move |_| {
        let bound = stund::Instant::now() + std::time::Duration::from_secs(10);
        while !ended.load(Ordering::SeqCst) {
            // a call of this thread blocks it: it is seen here and let go. The bound ends a test whose held call
            // another thread's later call hides.
            if at.waits_on(here) || stund::Instant::now() > bound {
                at.release();
                return true;
            }
            std::thread::yield_now();
        }
        false
    })
    .expect("the watcher");
    step();
    done.store(true, Ordering::SeqCst);
    let seen = saman::join(b, watcher).expect("the watcher ended");
    let called = seen || gate.waits_on(here);
    gate.release();
    called
}

/// What was asked of the files (an open, a forget) is done, and its answer is taken as the run loop takes it. The answer
/// is the poll's.
pub fn settle(app: &mut App, b: &saman::Blocking) -> Changed {
    app.flush_io();
    let got = app.poll_hub(b).expect("the answers");
    // an answer may start a job of its own (the recent list's write)
    app.flush_io();
    got
}
