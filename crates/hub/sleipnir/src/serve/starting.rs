//! The start of `serve` (docs/develop/sleipnir.md, "The start of `serve`"): the locks of the runner folder and of the
//! account, which a new `serve` waits for while the one before it ends, and the steps of the start, between which it looks
//! at its link. A start whose link has ended stops, so the locks are free for the next one.

use super::{Event, outbox};
use eitri::claim::{self, Claim, ClaimError};
use hofr::{Frame, FrameWriter};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;
use stund::Instant;

/// How long a new `serve` waits for the lock: below the time after which the hub gives a silent link up
/// (`jobs.sizing.link.lost-s`, 45 s), since it says `starting` once when the wait begins.
pub(super) const LOCK_WAIT: Duration = Duration::from_secs(30);

/// How long after its last word a step that goes on says how far it is: far below the hub's bound for a silent link, and few
/// enough words. It is read when a part of the step is done, so it is no timer.
const SAY_AGAIN: Duration = Duration::from_secs(1);

/// The most characters of a holder's file.
const HOLDER_BYTES: u64 = 4096;

/// What the holder of a lock says of itself, beside the lock (`serve-<hub>.json`, `drgnx-runner.json`): the lock's holder
/// is the file's one writer, and the file means something only while the lock is held.
#[derive(serde::Serialize, serde::Deserialize)]
struct Holder {
    pid: u32,
    state: String,
    /// Whose runner it is; none: the lock is in the runner's own folder, which says it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    of: Option<Of>,
}

/// Whose runner a `serve` is. Every hub has the same id, so the folder tells two hubs apart. It has one name: the lock of
/// the folder is taken first, and it refuses a path with a link in it. It stays the same over an update.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct Of {
    pub(super) hub: String,
    pub(super) root: PathBuf,
}

impl Holder {
    /// The holder in words: `process N, STATE`, after its folder and hub when it says them.
    fn words(&self) -> String {
        let of = self.of.as_ref().map_or(String::new(), |o| {
            format!("the runner in {} of hub {}, ", o.root.display(), o.hub)
        });
        format!("{of}process {}, {}", self.pid, self.state)
    }
}

/// A lock held for the life of a `serve`: the runner folder's (`<root>/serve-<hub>.lock`), or the account's
/// ([`super::account`]).
#[derive(Debug)]
pub(super) struct RootLock {
    _claim: Claim,
    who: PathBuf,
    of: Option<Of>,
}

/// The file of the holder's word, beside the lock file LOCK.
fn who_file(lock: &Path) -> PathBuf {
    lock.with_extension("json")
}

impl RootLock {
    fn new(claim: Claim, lock: &Path, of: Option<Of>) -> RootLock {
        RootLock {
            _claim: claim,
            who: who_file(lock),
            of,
        }
    }

    /// What this `serve` does now, for the next one that finds the lock held.
    pub(super) fn say(&self, b: &saman::Blocking, state: &str) {
        let word = Holder {
            pid: std::process::id(),
            state: state.into(),
            of: self.of.clone(),
        };
        let said = serde_json::to_vec(&word)
            .map_err(|e| e.to_string())
            .and_then(|t| eitri::replace_file(b, &self.who, &t).map_err(|e| e.to_string()));
        if let Err(e) = said {
            annall::eline!("sleipnir serve: {}: {e}", self.who.display());
        }
    }
}

/// The word beside LOCK; none: there is none that can be read.
fn word(b: &saman::Blocking, lock: &Path) -> Option<Holder> {
    let text = eitri::read_string(b, &who_file(lock), HOLDER_BYTES).ok()?;
    serde_json::from_str(&text).ok()
}

/// The holder of LOCK in words, as it says of itself.
fn holder(b: &saman::Blocking, lock: &Path) -> String {
    word(b, lock).map_or_else(|| "it does not say what it does".into(), |h| h.words())
}

/// The holder of LOCK in words, when it is another runner than OF.
fn another(b: &saman::Blocking, lock: &Path, of: &Of) -> Option<String> {
    word(b, lock)
        .filter(|h| h.of.as_ref().is_some_and(|o| o != of))
        .map(|h| h.words())
}

/// A claim that was not taken, as the start says it.
fn not_taken(lock: &Path, e: &ClaimError) -> villa::Error {
    villa::Error::io(format!("{}: {e}", lock.display()))
}

/// What a start asks of the one who runs it: the lock, and whether it goes on.
pub(super) trait Starting {
    /// The lock at LOCK. HELD: the words of a refusal, which name the holder. OF: whose runner this is, for a lock that
    /// runners of other hubs or folders ask for too: one that another of them holds is refused at once.
    fn lock(
        &mut self,
        b: &saman::Blocking,
        lock: &Path,
        of: Option<Of>,
        held: &dyn Fn(&str) -> String,
    ) -> villa::Result<RootLock>;

    /// The start comes to STEP; false: its link has ended, so it stops here.
    fn step(&mut self, step: &str) -> bool;

    /// The step the start is in has done DONE of OF parts: the hub hears it, so a step that works is never taken for one that
    /// hangs, and a step that hangs says nothing. False: as [`Starting::step`].
    fn goes_on(&mut self, done: usize, of: usize) -> bool;
}

/// A start with no link (a `serve` driven by hand): the lock at once or a refusal, and every step goes on.
pub(super) struct Unlinked;

impl Starting for Unlinked {
    fn lock(
        &mut self,
        b: &saman::Blocking,
        lock: &Path,
        of: Option<Of>,
        held: &dyn Fn(&str) -> String,
    ) -> villa::Result<RootLock> {
        match claim::take_alone(b, lock) {
            Ok(c) => Ok(RootLock::new(c, lock, of)),
            Err(ClaimError::Busy) => Err(villa::Error::unavailable(held(&holder(b, lock)))),
            Err(e) => Err(not_taken(lock, &e)),
        }
    }

    fn step(&mut self, _: &str) -> bool {
        true
    }

    fn goes_on(&mut self, _: usize, _: usize) -> bool {
        true
    }
}

/// A start on a link: RX is the loop's queue, which the link's reader feeds from the first moment.
pub(super) struct Linked<'a> {
    rx: &'a mpsc::Receiver<Event>,
    tx: mpsc::Sender<Event>,
    out: FrameWriter<outbox::Outbox>,
    wait: Duration,
    /// What came meanwhile, in its order: the loop's first events.
    early: VecDeque<Event>,
    /// The link has ended.
    gone: bool,
    /// The other runner that has the account: this start was refused for it.
    account: Option<String>,
    began: Instant,
    /// The step it is in, and the longest one so far.
    now: Option<(String, Instant)>,
    /// When the hub heard the last word.
    said: Instant,
    longest: Option<(String, Duration)>,
}

impl<'a> Linked<'a> {
    pub(super) fn new(
        rx: &'a mpsc::Receiver<Event>,
        tx: mpsc::Sender<Event>,
        out: outbox::Outbox,
        wait: Duration,
    ) -> Linked<'a> {
        Linked {
            rx,
            tx,
            out: FrameWriter::new(out),
            wait,
            early: VecDeque::new(),
            gone: false,
            account: None,
            began: Instant::now(),
            now: None,
            said: Instant::now(),
            longest: None,
        }
    }

    /// Whether the link ended during the start.
    pub(super) fn gone(&self) -> bool {
        self.gone
    }

    /// The start ended with WHY: when that is another runner that has the account, the hub hears it in a `bye`. Whether it
    /// is.
    pub(super) fn account_taken(&mut self, why: &str) -> bool {
        let Some(who) = self.account.take() else {
            return false;
        };
        let bye = Frame::Bye {
            why: why.into(),
            account: Some(who),
        };
        annall::done(self.out.write(&bye), "the bye of a refused start");
        true
    }

    /// The start is over: its line for the log, and what came meanwhile.
    pub(super) fn done(mut self) -> (Option<String>, VecDeque<Event>) {
        self.step_ended();
        let line = self.longest.map(|(step, long)| {
            format!(
                "the start took {} ms, the longest step {} ms ({step})",
                self.began.elapsed().as_millis(),
                long.as_millis()
            )
        });
        (line, self.early)
    }

    /// EV came during the start: an end of the link ends the start, and all else waits for the loop.
    fn came(&mut self, ev: Event) {
        match ev {
            Event::End => self.gone = true,
            Event::Broken(e) => {
                annall::eline!("sleipnir serve: the channel: {e}");
                self.gone = true;
            }
            ev => self.early.push_back(ev),
        }
    }

    /// Takes what has come; whether the link lives.
    fn link_lives(&mut self) -> bool {
        while let Ok(ev) = self.rx.try_recv() {
            self.came(ev);
        }
        !self.gone
    }

    /// The hub hears where the start is: WORD.
    fn say(&mut self, word: &str) {
        self.said = Instant::now();
        let said = self.out.write(&Frame::Starting { step: word.into() });
        // the link's writer ended: no hub hears this `serve` any more
        if said.is_err() {
            self.gone = true;
        }
    }

    /// The step the start was in is over: its length counts.
    fn step_ended(&mut self) {
        if let Some((step, since)) = self.now.take() {
            let long = since.elapsed();
            if self.longest.as_ref().is_none_or(|(_, l)| long > *l) {
                self.longest = Some((step, long));
            }
        }
    }

    /// The start comes to STEP: the one before it is over, and the hub hears it.
    fn begins(&mut self, step: &str) {
        self.step_ended();
        self.now = Some((step.into(), Instant::now()));
        self.say(step);
    }

    /// The lock at LOCK, which another `serve` holds now, waited for: the first of the lock, the link's end and the
    /// deadline. None: the holder stayed past the deadline.
    fn wait_for(&mut self, b: &saman::Blocking, lock: &Path) -> villa::Result<Option<Claim>> {
        let who = holder(b, lock);
        annall::eline!("sleipnir serve: waits for the old serve ({who})");
        self.begins(&format!("waits for the old serve ({who})"));
        // the kernel says when the lock is free, to a thread that waits in `flock`. It outlives a start that ends first: its
        // claim then meets a closed queue and goes, and at the end of the process so does the thread
        let (tx, path) = (self.tx.clone(), lock.to_path_buf());
        saman::spawn_thread("serve-lock", move |b| {
            // a start that has ended needs no lock: the claim that comes back in the error drops here
            drop(tx.send(Event::RootLock(claim::hold(b, &path))));
        })?;
        let began = Instant::now();
        loop {
            // timer: deadline — LOCK_WAIT: a holder that hangs sends no event
            let left = self.wait.saturating_sub(began.elapsed());
            match saman::recv_timeout(b, self.rx, left) {
                // the link is looked at first: it may have ended before the lock came, and then this start needs none
                Ok(Event::RootLock(got)) if self.link_lives() => {
                    return got.map(Some).map_err(|e| not_taken(lock, &e));
                }
                Ok(Event::RootLock(_)) => {}
                Ok(ev) => self.came(ev),
                Err(mpsc::RecvTimeoutError::Timeout) => return Ok(None),
                Err(mpsc::RecvTimeoutError::Disconnected) => self.gone = true,
            }
            if self.gone {
                return Err(super::link_gone());
            }
        }
    }
}

impl Starting for Linked<'_> {
    fn lock(
        &mut self,
        b: &saman::Blocking,
        lock: &Path,
        of: Option<Of>,
        held: &dyn Fn(&str) -> String,
    ) -> villa::Result<RootLock> {
        match claim::take_alone(b, lock) {
            Err(ClaimError::Busy) => {}
            got => {
                return got
                    .map(|c| RootLock::new(c, lock, of))
                    .map_err(|e| not_taken(lock, &e));
            }
        }
        // another runner's lock is not waited for: a wait could take it while that runner starts again
        if let Some(who) = of.as_ref().and_then(|o| another(b, lock, o)) {
            let why = held(&who);
            self.account = Some(who);
            return Err(villa::Error::unavailable(why));
        }
        match self.wait_for(b, lock)? {
            Some(c) => Ok(RootLock::new(c, lock, of)),
            // its word now: it may have come to its end since
            None => Err(villa::Error::unavailable(held(&holder(b, lock)))),
        }
    }

    fn step(&mut self, step: &str) -> bool {
        self.begins(step);
        self.link_lives()
    }

    fn goes_on(&mut self, done: usize, of: usize) -> bool {
        if self.said.elapsed() >= SAY_AGAIN
            && let Some((step, _)) = &self.now
        {
            let word = format!("{step}, {done} of {of}");
            self.say(&word);
        }
        self.link_lives()
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: [D] a start's lock and its steps over a queue that the test fills; the waits are bounded in real time.
    use super::*;
    use hofr::FrameReader;
    use saman::Blocking;
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    /// A failure's bound, never what makes a test pass.
    const BOUND: Duration = Duration::from_secs(20);

    /// What the link's writer wrote.
    #[derive(Clone, Default)]
    struct Wrote(Arc<Mutex<Vec<u8>>>);

    impl Write for Wrote {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            saman::lock(&self.0).extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// RUN with a start that waits WAIT for its lock, and what the start told the hub.
    fn with_start<T>(
        b: &Blocking,
        wait: Duration,
        run: impl FnOnce(Linked<'_>, &mpsc::Sender<Event>) -> T,
        rx: &mpsc::Receiver<Event>,
        tx: &mpsc::Sender<Event>,
    ) -> (T, Vec<String>) {
        let wrote = Wrote::default();
        let (out, writer) = outbox::start(wrote.clone(), outbox::FRAMES).unwrap();
        let got = run(Linked::new(rx, tx.clone(), out, wait), tx);
        // the start and its end of the queue are gone: the writer ends when all is written
        saman::join(b, writer).unwrap();
        let bytes = std::mem::take(&mut *saman::lock(&wrote.0));
        let mut r = FrameReader::new(&bytes[..]);
        let mut said = vec![];
        while let Some(f) = r.read().unwrap() {
            if let Frame::Starting { step } = f {
                said.push(step);
            }
        }
        (got, said)
    }

    /// [D] A holder that stays is named in the refusal: its process and what it does. The hub heard before that the start
    /// waits.
    #[test]
    fn a_holder_that_stays_is_named_in_the_refusal() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let lock = d.path().join("serve-hub.lock");
            let old = RootLock::new(claim::take_alone(b, &lock).unwrap(), &lock, None);
            old.say(b, "ending");
            let (tx, rx) = mpsc::channel();
            let (got, said) = with_start(
                b,
                Duration::ZERO,
                |mut s, _| s.lock(b, &lock, None, &|who| format!("held by {who}")),
                &rx,
                &tx,
            );
            let e = got.expect_err("the lock is held");
            let holder = format!("process {}, ending", std::process::id());
            assert_eq!(e.kind(), villa::Kind::Unavailable);
            assert_eq!(e.message(), format!("held by {holder}"));
            assert_eq!(said, [format!("waits for the old serve ({holder})")]);
        })
        .unwrap();
    }

    /// [D] Two starts wait, and the lock goes to the one whose link has ended meanwhile: it looks at its link before
    /// anything else and lets the lock go, so the other one gets it.
    #[test]
    fn a_start_that_gets_the_lock_after_its_link_ended_lets_it_go() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let lock = d.path().join("serve-hub.lock");
            let taken = claim::take_alone(b, &lock).unwrap();
            let (tx, rx) = mpsc::channel();
            // the order that the row is for: the lock comes first, and the end of the link is behind it
            saman::delivered(tx.send(Event::RootLock(Ok(taken))), "the lock");
            saman::delivered(tx.send(Event::End), "the end");
            let (got, _) = with_start(
                b,
                BOUND,
                |mut s, _| {
                    let got = s.lock(b, &lock, None, &|who| who.into());
                    (got.map(|_| ()).map_err(|e| e.kind()), s.gone())
                },
                &rx,
                &tx,
            );
            assert_eq!(got, (Err(villa::Kind::Cancelled), true));
            // the other one that waits here is this start's own thread: it gets the lock now
            let next = saman::recv_timeout(b, &rx, BOUND);
            assert!(
                matches!(next, Ok(Event::RootLock(Ok(_)))),
                "the lock was not let go"
            );
        })
        .unwrap();
    }

    /// [D] (the desktop, 2026-12-22: 12 dials met a start that did not see that its link had ended, for up to 226 s) The
    /// start looks at its link at each step: it goes on while the link lives, whatever came, and stops at the first step
    /// after the link's end. What came meanwhile is the loop's, in its order.
    #[test]
    fn a_start_stops_at_the_first_step_after_its_link_ended() {
        saman::entry(|b| {
            let (tx, rx) = mpsc::channel();
            let ((), said) = with_start(
                b,
                BOUND,
                |mut s, tx| {
                    assert!(s.step("one"), "a link that lives");
                    for at in [1, 2] {
                        saman::delivered(
                            tx.send(Event::Frame(Frame::Ping { at, ms: 0 })),
                            "a ping",
                        );
                    }
                    assert!(s.step("two") && !s.gone(), "a frame is no end");
                    saman::delivered(tx.send(Event::End), "the end");
                    assert!(!s.step("three"), "the start went on without its link");
                    assert!(!s.step("four") && s.gone(), "an end stays an end");
                    let (_, early) = s.done();
                    let pings: Vec<u64> = early
                        .into_iter()
                        .filter_map(|e| match e {
                            Event::Frame(Frame::Ping { at, .. }) => Some(at),
                            _ => None,
                        })
                        .collect();
                    assert_eq!(pings, [1, 2]);
                },
                &rx,
                &tx,
            );
            // the hub needs only the last word, so an earlier one may be left out
            assert!(!said.is_empty(), "the hub heard no step");
        })
        .unwrap();
    }

    /// [D] The log says how long a start took and which of its steps took the longest.
    #[test]
    fn a_start_says_its_length_and_its_longest_step() {
        saman::entry(|b| {
            let clock = stund::Manual::default();
            let _clock = clock.on_this_thread();
            let (tx, rx) = mpsc::channel();
            let (line, _) = with_start(
                b,
                BOUND,
                |mut s, _| {
                    for (step, ms) in [("the lock", 5), ("the register", 700), ("the rest", 20)] {
                        s.step(step);
                        clock.advance(Duration::from_millis(ms));
                    }
                    s.done().0
                },
                &rx,
                &tx,
            );
            assert_eq!(
                line.as_deref(),
                Some("the start took 725 ms, the longest step 700 ms (the register)")
            );
        })
        .unwrap();
    }

    /// The lock as it is, and a stop at the step named here.
    struct StopAt(&'static str);

    impl Starting for StopAt {
        fn lock(
            &mut self,
            b: &Blocking,
            lock: &Path,
            of: Option<Of>,
            held: &dyn Fn(&str) -> String,
        ) -> villa::Result<RootLock> {
            Unlinked.lock(b, lock, of, held)
        }

        fn step(&mut self, step: &str) -> bool {
            step != self.0
        }

        fn goes_on(&mut self, _: usize, _: usize) -> bool {
            true
        }
    }

    /// [D] (the desktop, 2026-12-29: a step of 69 s had one word at its begin, and the hub ended each start after 45 s of
    /// silence) A step that takes long says how far it is, at most once a second; one that gets no further says nothing, so the
    /// hub's bound for a silent link still ends it. Its length counts as one step.
    #[test]
    fn a_long_step_says_how_far_it_is_and_one_that_stands_says_nothing() {
        saman::entry(|b| {
            let clock = stund::Manual::default();
            let _clock = clock.on_this_thread();
            let (tx, rx) = mpsc::channel();
            let wrote = Wrote::default();
            let (out, writer) = outbox::start(wrote.clone(), outbox::FRAMES).unwrap();
            let mut s = Linked::new(&rx, tx.clone(), out, BOUND);
            let said = || {
                let bytes = saman::lock(&wrote.0).clone();
                let mut r = FrameReader::new(&bytes[..]);
                let mut said = vec![];
                while let Ok(Some(f)) = r.read() {
                    if let Frame::Starting { step } = f {
                        said.push(step);
                    }
                }
                said
            };
            // the lane keeps only the newest word, so each one is waited for before the next
            let heard = |n: usize| {
                raun::wait_for(BOUND, || said().len() >= n).expect("the hub hears the word");
                said()
            };
            assert!(s.step("the attempts"));
            heard(1);
            assert!(s.goes_on(1, 500), "in the first second it says no more");
            clock.advance(Duration::from_secs(1));
            assert!(s.goes_on(2, 500));
            heard(2);
            assert!(s.goes_on(3, 500));
            // it stands here: a minute with no call has no word
            clock.advance(Duration::from_secs(60));
            assert_eq!(said().len(), 2);
            assert!(s.goes_on(4, 500));
            assert_eq!(
                heard(3),
                [
                    "the attempts",
                    "the attempts, 2 of 500",
                    "the attempts, 4 of 500"
                ]
            );
            saman::delivered(tx.send(Event::End), "the end");
            assert!(!s.goes_on(5, 500), "it went on without its link");
            let (line, _) = s.done();
            assert_eq!(
                line.as_deref(),
                Some("the start took 61000 ms, the longest step 61000 ms (the attempts)")
            );
            saman::join(b, writer).unwrap();
        })
        .unwrap();
    }

    /// [D] A guard (it passes from the first): a start that stops at a step lets the lock go, and the next one starts.
    #[test]
    fn a_start_that_stops_leaves_the_folder_to_the_next_one() {
        use crate::serve::platform::fake::Fake;
        use crate::serve::{Config, Serve};
        saman::entry(|b| {
            for step in ["the machine", "the running attempts"] {
                let d = tempfile::tempdir().unwrap();
                let cfg = || Config {
                    root: d.path().join("root"),
                    prefix: "t".into(),
                    hub_id: "hubA".into(),
                    name: "fake".into(),
                    watchdog: None,
                    allow: Default::default(),
                    io_pct: None,
                    island: None,
                    features: vec![],
                    exe: None,
                    light: false,
                };
                let fake = || Box::new(Fake::new(d.path().join("run")));
                let stopped = Serve::begin(b, cfg(), Vec::new(), fake(), &mut StopAt(step));
                assert!(
                    stopped.is_err_and(|e| e.kind() == villa::Kind::Cancelled),
                    "{step}"
                );
                assert!(
                    Serve::with_platform(b, cfg(), Vec::new(), fake()).is_ok(),
                    "{step}: the next start"
                );
            }
        })
        .unwrap();
    }
}
