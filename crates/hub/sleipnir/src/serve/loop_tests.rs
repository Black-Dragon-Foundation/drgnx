//! `serve`'s loop with its calls on their classes (serve frame loop design, items 2, 3 and 5): the loop runs on a
//! thread of its own over a link the test plays the hub on, and the fake platform holds one of its calls at a gate.
//!
//! test-pattern: [D] the real loop (`run_on`) over channels, the fake machine; waits are for frames or for the gate's
//! word, bounded in real time.

use super::platform::fake::{Fake, Gate};
use super::*;
use hofr::{FrameReader, SlowCall};
use std::sync::mpsc::{Receiver, Sender};

/// How long a test waits for a frame it expects (a failure's bound, never what makes a test pass).
const WAIT: Duration = Duration::from_secs(20);

/// The hub's end of the link: frames to `serve`, and the frames it wrote.
struct Hub {
    to: Option<Sender<Vec<u8>>>,
    from: Receiver<Frame>,
    ended: Receiver<i32>,
}

/// Bytes from a channel, as a pipe gives them: an end when the sender is gone.
struct ChanRead {
    rx: Receiver<Vec<u8>>,
    buf: Vec<u8>,
    at: usize,
}

impl Read for ChanRead {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.at == self.buf.len() {
            // the loop's thread is no runtime's, and `Read::read` carries no token: this makes its own
            match saman::entry(|b| saman::recv(b, &self.rx))
                .expect("the loop's thread takes the token")
            {
                Ok(b) => {
                    self.buf = b;
                    self.at = 0;
                }
                Err(_) => return Ok(0),
            }
        }
        let n = out.len().min(self.buf.len() - self.at);
        out[..n].copy_from_slice(&self.buf[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// Bytes into a channel.
struct ChanWrite(Sender<Vec<u8>>);

impl Write for ChanWrite {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0
            .send(b.to_vec())
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The config of a test's `serve` in D.
fn cfg(d: &Path) -> Config {
    Config {
        root: d.join("root"),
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
    }
}

/// `serve`'s loop on a thread over the fake FAKE in D; the hub's end of its link.
fn start(d: &Path, fake: Fake) -> Hub {
    start_said(d, fake, Box::new(|_| {}))
}

/// [`start`], with the owner's watchdog saying to SAY.
fn start_said(d: &Path, fake: Fake, say: calls::Say) -> Hub {
    start_cfg(cfg(d), fake, say)
}

/// [`start_said`] on CFG.
fn start_cfg(cfg: Config, fake: Fake, say: calls::Say) -> Hub {
    let (to, rx) = mpsc::channel();
    let (out_tx, out_rx) = mpsc::channel();
    let (frames_tx, from) = mpsc::channel();
    let (ended_tx, ended) = mpsc::channel();
    let input = ChanRead {
        rx,
        buf: vec![],
        at: 0,
    };
    saman::spawn_thread("serve-under-test", move |b| {
        let rc = frame_loop::run_said(
            b,
            cfg,
            input,
            ChanWrite(out_tx),
            move |_| Ok(Box::new(fake) as Box<dyn Platform>),
            say,
        );
        saman::delivered(ended_tx.send(rc), "the test's end");
    })
    .unwrap();
    saman::spawn_thread("hub-reads", move |_b| {
        let mut r = FrameReader::new(std::io::BufReader::new(ChanRead {
            rx: out_rx,
            buf: vec![],
            at: 0,
        }));
        while let Ok(Some(f)) = r.read() {
            if frames_tx.send(f).is_err() {
                return;
            }
        }
    })
    .unwrap();
    Hub {
        to: Some(to),
        from,
        ended,
    }
}

impl Hub {
    fn send(&self, f: &Frame) {
        let mut w = FrameWriter::new(Vec::new());
        w.write(f).unwrap();
        if let Some(to) = &self.to {
            to.send(w.into_inner()).unwrap();
        }
    }

    /// The first frame PICK takes within WITHIN; none when it did not come.
    fn next_within<T>(
        &self,
        b: &saman::Blocking,
        within: Duration,
        mut pick: impl FnMut(&Frame) -> Option<T>,
    ) -> Option<T> {
        let begun = stund::real::instant();
        loop {
            let left = within.checked_sub(begun.elapsed())?;
            match saman::recv_timeout(b, &self.from, left) {
                Ok(f) => {
                    if let Some(t) = pick(&f) {
                        return Some(t);
                    }
                }
                Err(_) => return None,
            }
        }
    }

    /// The first frame PICK takes; WHAT names it when it does not come.
    fn next<T>(&self, b: &saman::Blocking, what: &str, pick: impl FnMut(&Frame) -> Option<T>) -> T {
        self.next_within(b, WAIT, pick)
            .unwrap_or_else(|| panic!("no {what} within {} s", WAIT.as_secs()))
    }

    fn hello(&self) {
        self.hello_as(forseti::MachineRole::Dedicated);
    }

    /// [`Self::hello`] for a machine of ROLE (a dedicated machine is always away: only another role has a person's mode).
    fn hello_as(&self, role: forseti::MachineRole) {
        // the hub's order: the machine's role and keys first, then the hello
        self.send(&Frame::Machine {
            role,
            sizing: Box::default(),
        });
        self.send(&Frame::Hello {
            version: PROTO_VERSION,
            hub_id: "hubA".into(),
        });
    }

    /// The link ends: `serve` exits.
    fn close(mut self, b: &saman::Blocking) {
        self.to = None;
        let rc = saman::recv_timeout(b, &self.ended, WAIT).expect("serve ended");
        assert_eq!(rc, 0);
    }
}

fn ping(at: u64) -> Frame {
    Frame::Ping { at, ms: at * 1000 }
}

/// The pong to `ping(AT)`: its slow call.
fn pong(at: u64) -> impl FnMut(&Frame) -> Option<Option<SlowCall>> {
    move |f| match f {
        Frame::Pong { at: a, slow, .. } if *a == at => Some(slow.clone()),
        _ => None,
    }
}

fn r(job: &str) -> JobRef {
    JobRef {
        job: job.into(),
        attempt: 1,
        nonce: hofr::Nonce([1; 16]),
    }
}

fn offer(job: &str) -> Frame {
    Frame::Job {
        r: r(job),
        spec: Box::new(super::tests_spec()),
        priority: forseti::Priority::P3,
        expected: None,
        input_key: String::new(),
        head: None,
        est: super::warm_est(512),
    }
}

/// A fake machine in D whose calls named HELD wait at a gate.
fn gated(
    b: &saman::Blocking,
    d: &Path,
    held: &'static str,
) -> (Fake, Sender<()>, Receiver<&'static str>) {
    let runtime = d.join("run");
    eitri::fs::create_dir_all(b, &runtime).unwrap();
    let (gate, open, said) = Gate::new(held);
    let fake = Fake {
        gate: Some(gate),
        ..Fake::new(runtime)
    };
    (fake, open, said)
}

/// Waits until the gate hears the call NAME.
fn heard(b: &saman::Blocking, said: &Receiver<&'static str>, name: &str) {
    let begun = stund::real::instant();
    while let Ok(n) = saman::recv_timeout(b, said, WAIT.saturating_sub(begun.elapsed())) {
        if n == name {
            return;
        }
    }
    panic!("the fake never heard `{name}`");
}

/// [D] (serve frame loop design, item 2: a slow machine call ended the link on 2026-12-08) While the hello's contract
/// call is held, a `ping` gets its `pong` within 200 ms of real time; the `hello-ok` follows when the call ends.
#[test]
fn a_pong_answers_while_a_blocking_call_is_held() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, open, said) = gated(b, d.path(), "contract");
        let hub = start(d.path(), fake);
        hub.hello();
        heard(b, &said, "contract");
        hub.send(&ping(7));
        assert!(
            hub.next_within(b, Duration::from_millis(200), pong(7))
                .is_some(),
            "no pong within 200 ms while the contract call is held"
        );
        drop(open);
        hub.next(b, "the hello-ok", |f| {
            matches!(f, Frame::HelloOk { .. }).then_some(())
        });
        hub.close(b);
    })
    .unwrap();
}

/// [D] (audit A2, 2026-12-17: the desktop's serve said "no inventory" in its own log only) A register that `serve`
/// cannot read is told to the hub in the `hello-ok` and in each `probe-result`, with the file and the error, so the
/// hub and the user see why every offer is refused.
#[test]
fn a_register_that_cannot_be_read_is_told_in_hello_ok_and_probe_result() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("root");
        eitri::fs::create_dir_all(b, &root).unwrap();
        eitri::replace_file(
            b,
            &root.join(crate::sync::register::FILE),
            b"{\"version\": 3, \"items\": [".as_slice(),
        )
        .unwrap();
        let hub = start(d.path(), Fake::new(d.path().join("run")));
        hub.hello();
        let told = |m: &Vec<hofr::Missing>| {
            m.iter()
                .find(|m| m.what.contains(crate::sync::register::FILE))
                .map(|m| m.what.clone())
        };
        let said = hub.next(b, "the hello-ok", |f| match f {
            Frame::HelloOk { missing, .. } => Some(told(missing)),
            _ => None,
        });
        assert!(said.is_some(), "the hello-ok does not name the register");
        hub.send(&Frame::Probe);
        let said = hub.next(b, "the probe-result", |f| match f {
            Frame::ProbeResult { missing, .. } => Some(told(missing)),
            _ => None,
        });
        assert!(
            said.is_some(),
            "the probe-result does not name the register"
        );
        hub.close(b);
    })
    .unwrap();
}

/// The `starting` frame of a `serve` that waits for the lock: its words.
fn waits(f: &Frame) -> Option<String> {
    match f {
        Frame::Starting { step } if step.starts_with("waits for the old serve") => {
            Some(step.clone())
        }
        _ => None,
    }
}

/// [D] (the desktop, December 2026: 71 dials refused with "another serve of hub hub holds the runner folder") A new
/// `serve` waits while the old one still holds the runner folder, tells the hub so before its `hello-ok`, with the
/// holder's process and state, and starts when the old one has let go. A frame that came while it waited is answered.
#[test]
fn a_second_serve_waits_for_the_first_and_says_so() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let hello_ok = |f: &Frame| matches!(f, Frame::HelloOk { .. }).then_some(());
        let old = start(d.path(), Fake::new(d.path().join("run")));
        old.hello();
        old.next(b, "the first hello-ok", hello_ok);
        let new = start(d.path(), Fake::new(d.path().join("run")));
        new.hello();
        new.send(&ping(9));
        let said = new.next(b, "the word that it waits", waits);
        let holder = format!("process {}, serving", std::process::id());
        assert!(said.contains(&holder), "{said}");
        old.close(b);
        // the hello came first, so its answer does; the ping's follows
        let mut greeted = false;
        new.next(b, "the pong to the early ping", |f| {
            greeted |= matches!(f, Frame::HelloOk { .. });
            matches!(f, Frame::Pong { at: 9, .. }).then_some(())
        });
        if !greeted {
            new.next(b, "the second hello-ok", hello_ok);
        }
        new.close(b);
    })
    .unwrap();
}

/// [D] A hub hands its runner over: the old `serve` still holds the account for some time. The new `serve` of the same
/// hub is no second runner, also when its folder is named through a link: it says that it waits, and it starts when the
/// old one has ended.
#[test]
fn the_next_serve_of_a_hub_waits_while_the_old_one_still_has_the_account() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (run, root) = (d.path().join("run"), d.path().join("root"));
        for made in [&run, &root] {
            eitri::fs::create_dir_all(b, made).unwrap();
        }
        let (by_link, root) = (
            d.path().join("by-link"),
            eitri::fs::canonicalize(b, &root).unwrap(),
        );
        eitri::fs::symlink(b, &root, &by_link).unwrap();
        let lock = run.join(super::account::LOCK);
        let old = eitri::claim::take_alone(b, &lock).unwrap();
        let word = serde_json::json!({"pid": 7, "state": "ending",
            "of": {"hub": "hubA", "root": root}});
        eitri::replace_file(b, &lock.with_extension("json"), word.to_string().as_bytes()).unwrap();
        let by_link = Config {
            root: by_link,
            ..cfg(d.path())
        };
        let new = start_cfg(by_link, Fake::new(run), Box::new(|_| {}));
        new.hello();
        let said = new.next(b, "the word that it waits, before its hello-ok", |f| {
            if matches!(f, Frame::HelloOk { .. } | Frame::Bye { .. }) {
                return Some(format!("it did not wait: {f:?}"));
            }
            waits(f)
        });
        assert!(said.contains("process 7, ending"), "{said}");
        drop(old);
        new.next(b, "the hello-ok", |f| {
            matches!(f, Frame::HelloOk { .. }).then_some(())
        });
        new.close(b);
    })
    .unwrap();
}

/// [D] The runner of a second hub is refused at once: its `bye` names the first one's folder, its exit status says that no
/// one starts it again, and it leaves no wait behind. So the first hub's restart gets the account back, and the second one
/// is refused as before.
#[test]
fn a_refused_runner_does_not_take_the_account_while_the_first_one_restarts() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let run = d.path().join("run");
        let first = || {
            let hub = start(d.path(), Fake::new(run.clone()));
            hub.hello();
            hub.next(b, "the first runner's hello-ok", |f| {
                matches!(f, Frame::HelloOk { .. }).then_some(())
            });
            hub
        };
        let refused = || {
            let other = Config {
                root: d.path().join("root-b"),
                ..cfg(d.path())
            };
            // no hello: a serve that is refused may have ended before the hub writes
            let hub = start_cfg(other, Fake::new(run.clone()), Box::new(|_| {}));
            let who = hub.next(b, "the second runner's bye", |f| match f {
                Frame::Bye { account, .. } => Some(account.clone()),
                _ => None,
            });
            let who = who.expect("a bye that names the account's runner");
            let folder = d.path().join("root").display().to_string();
            assert!(who.contains(&format!("{folder} ")), "{who}");
            let rc = saman::recv_timeout(b, &hub.ended, WAIT).expect("the refused serve ended");
            assert_eq!(rc, super::account::TAKEN_RC);
        };
        let one = first();
        refused();
        one.close(b);
        let again = first();
        refused();
        again.close(b);
    })
    .unwrap();
}

/// [D] A `serve` whose link ends while it waits for the lock ends at once, with the old one still at work: the next dial
/// finds no second one that waits.
#[test]
fn a_serve_whose_link_ends_while_it_waits_ends() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let old = start(d.path(), Fake::new(d.path().join("run")));
        old.hello();
        old.next(b, "the first hello-ok", |f| {
            matches!(f, Frame::HelloOk { .. }).then_some(())
        });
        let new = start(d.path(), Fake::new(d.path().join("run")));
        new.next(b, "the word that it waits", waits);
        new.close(b);
        old.send(&ping(3));
        old.next(b, "the old one's pong", pong(3));
        old.close(b);
    })
    .unwrap();
}

/// [D] (the desktop, 2026-12-22: "no frame for 45 s: the link is lost" after a loop that stood still for 76 s, with the
/// hub's pings in its queue) A frame counts when the link's reader hears it, not when the loop comes to it: a loop that
/// stood still past the bound goes on, and a link that said nothing for that long is lost.
#[test]
fn a_loop_that_stood_still_with_a_frame_in_its_queue_keeps_the_link() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path().join("run"));
        let mut s = Serve::with_platform(b, cfg(d.path()), Vec::new(), Box::new(fake)).unwrap();
        let arrived = Arrived::new(std::sync::Mutex::new(stund::Instant::now()));
        s.arrived = Some(arrived.clone());
        let lost = s.sizing.link.sane().lost();
        clock.advance(lost);
        let mut w = FrameWriter::new(Vec::new());
        w.write(&ping(1)).unwrap();
        let (tx, _rx) = mpsc::channel();
        frame_loop::read_link(io::Cursor::new(w.into_inner()), &tx, &arrived);
        assert!(
            s.tick(b) == Next::Go,
            "the link is lost with a frame in the queue"
        );
        clock.advance(lost);
        assert!(s.tick(b) == Next::Stop, "a silent link is kept");
    })
    .unwrap();
}

/// [D] (serve frame loop design, item 5) The pong names the oldest call in flight: the held contract call, with an age
/// at least the time it has been held.
#[test]
fn a_pong_names_the_oldest_slow_call() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, open, said) = gated(b, d.path(), "contract");
        let hub = start(d.path(), fake);
        hub.hello();
        heard(b, &said, "contract");
        let held_since = stund::real::instant();
        // a second call lines up behind it: the pong still names the oldest
        hub.send(&Frame::Probe);
        hub.send(&ping(8));
        let held_ms = u64::try_from(held_since.elapsed().as_millis()).unwrap();
        let slow = hub.next(b, "the pong", pong(8)).expect("a slow call named");
        assert_eq!(slow.label, "hello", "{slow:?}");
        assert_eq!(slow.attempt, None, "{slow:?}");
        assert!(slow.age_ms >= held_ms, "{slow:?}, held {held_ms} ms");
        drop(open);
        hub.next(b, "the hello-ok", |f| {
            matches!(f, Frame::HelloOk { .. }).then_some(())
        });
        hub.send(&ping(9));
        hub.next(b, "the pong after", pong(9));
        hub.close(b);
    })
    .unwrap();
}

/// [D] (serve frame loop design, item 3) A `cancel` that comes while its attempt's launch is held waits its turn: the
/// loop goes on (a ping is answered), the kill comes after the launch, in order.
#[test]
fn a_frame_for_a_busy_attempt_waits_its_turn() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, open, said) = gated(b, d.path(), "launch");
        let calls = fake.calls.clone();
        let hub = start(d.path(), fake);
        hub.hello();
        hub.next(b, "the hello-ok", |f| {
            matches!(f, Frame::HelloOk { .. }).then_some(())
        });
        hub.send(&offer("j1"));
        hub.next(b, "the admit", |f| {
            matches!(f, Frame::Admit { .. }).then_some(())
        });
        hub.send(&Frame::Start {
            r: r("j1"),
            image: Some(TESTS_IMAGE.into()),
            env: vec![],
            net_hosts: vec![],
            net: vec![],
            pins: vec![],
            parser: String::new(),
        });
        heard(b, &said, "launch");
        hub.send(&Frame::Cancel { r: r("j1") });
        hub.send(&ping(3));
        hub.next(b, "the pong while the launch is held", pong(3));
        assert!(
            saman::lock(&calls).killed.is_empty(),
            "the cancel ran before the launch ended"
        );
        drop(open);
        hub.next(b, "started", |f| {
            matches!(f, Frame::Started { .. }).then_some(())
        });
        heard(b, &said, "kill");
        assert_eq!(saman::lock(&calls).killed, vec!["j1_1".to_string()]);
        hub.close(b);
    })
    .unwrap();
}

/// [D] (serve frame loop design, item 5; Batch 2b) The loop held past its budget (1 s) in one step, here the making of
/// its first cleanup pass at its start: the owner's watchdog says so, naming the step, while the loop is still held.
#[test]
fn the_watchdog_says_when_the_loop_stands_still() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, open, said) = gated(b, d.path(), "cleanup-pass");
        let (say_tx, lines) = mpsc::channel::<String>();
        let hub = start_said(
            d.path(),
            fake,
            Box::new(move |line| {
                saman::delivered(say_tx.send(line.to_string()), "a line");
            }),
        );
        heard(b, &said, "cleanup-pass");
        let line = saman::recv_timeout(b, &lines, WAIT)
            .expect("the watchdog said nothing while the loop was held");
        assert!(line.contains("stood still in a start"), "{line}");
        drop(open);
        // and its whole length once it moves again: the first line says only that the budget was passed (desktop,
        // 2026-12-22: "stood still for 1106 ms" was the start of a stand-still that lost the link)
        let line = saman::recv_timeout(b, &lines, WAIT).expect("no line for the end of it");
        let ms: u64 = line
            .split_once("moves again after ")
            .and_then(|(_, l)| l.split_once(" ms"))
            .and_then(|(n, _)| n.parse().ok())
            .unwrap_or_else(|| panic!("{line}"));
        assert!(ms > 1000 && line.contains("start"), "{line}");
        hub.hello();
        hub.next(b, "the hello-ok", |f| {
            matches!(f, Frame::HelloOk { .. }).then_some(())
        });
        hub.close(b);
    })
    .unwrap();
}

/// [D] pure (the desktop, 2026-12-22: four stand-stills of the loop of 1.0 to 1.2 s said only "in a event") Each kind
/// of event names itself in the owner's beat, so the watchdog's line says which kind held the loop.
#[test]
fn each_kind_of_event_names_itself_in_the_owners_beat() {
    let label = |e: &Event| calls::OWNER_LABELS[e.beat()];
    assert_eq!(label(&Event::Done(1, Ok(Box::new(())))), "call's end");
    assert_eq!(label(&Event::Pressure), "pressure event");
    assert_eq!(label(&Event::Changed(Vec::new())), "folder change");
    assert_eq!(label(&Event::Cleaned), "cleanup's end");
    assert_eq!(label(&Event::Frame(ping(1))), "frame");
}

/// [D] (serve frame loop design, item 2; the concurrency audit, C4) With the machine's read held (the admission reads the
/// machine), the offers that come meanwhile wait in the owner, one is sent to the class at a time (so the class is never
/// full, and each is weighed against the ones admitted before it); the loop never waits for the class: a ping is
/// answered, and when the read goes on every offer is answered.
#[test]
fn offers_wait_in_the_owner_while_the_admission_is_held_and_the_loop_never_waits() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, open, said) = gated(b, d.path(), "machine");
        let gated_now = fake.machine_gated.clone();
        let hub = start(d.path(), fake);
        hub.hello();
        hub.next(b, "the hello-ok", |f| {
            matches!(f, Frame::HelloOk { .. }).then_some(())
        });
        *saman::lock(&gated_now) = true;
        hub.send(&offer("j0"));
        heard(b, &said, "machine");
        for n in 1..=17 {
            hub.send(&offer(&format!("j{n}")));
        }
        hub.send(&ping(4));
        hub.next_within(b, WAIT, pong(4))
            .expect("the loop waited for the held admission");
        drop(open);
        let mut answered = std::collections::BTreeSet::new();
        while answered.len() < 18 {
            let job = hub
                .next_within(b, WAIT, |f| match f {
                    Frame::Admit { r, .. } | Frame::Refuse { r, .. } => Some(r.job.clone()),
                    _ => None,
                })
                .expect("an offer was never answered");
            answered.insert(job);
        }
        hub.close(b);
    })
    .unwrap();
}

/// [D] (artifact placement spec §5.4: a stopped copy ends; W3 row try 3, 2026-12-09: a consumer's stop left its copy
/// "stopping" for ever) The hub's `copy-cancel` of a copy this runner imports is answered by an `imported` frame
/// that says the import was cancelled: the hub ends a stopped copy on the target's `imported` alone.
#[test]
fn a_cancelled_import_answers_imported_so_the_hub_ends_the_copy() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let hub = start(d.path(), Fake::new(d.path().join("run")));
        hub.hello();
        hub.next(b, "the hello-ok", |f| {
            matches!(f, Frame::HelloOk { .. }).then_some(())
        });
        hub.send(&Frame::ImportBegin {
            copy: "cp1".into(),
            project: "p".into(),
            key: "a".repeat(64),
            variant: forseti::artifact::Variant::Author,
            kind: "image".into(),
            total: 4096,
            digest: "sha256:d".into(),
        });
        hub.next(b, "the import-part", |f| {
            matches!(f, Frame::ImportPart { copy, .. } if copy == "cp1").then_some(())
        });
        hub.send(&Frame::CopyCancel { copy: "cp1".into() });
        let error = hub.next(b, "the imported of a cancelled import", |f| match f {
            Frame::Imported {
                copy,
                digest,
                error,
            } if copy == "cp1" => Some((digest.clone(), error.clone())),
            _ => None,
        });
        assert!(error.0.is_none() && error.1.is_some(), "{error:?}");
        hub.close(b);
    })
    .unwrap();
}

/// A ping and its pong: the loop has handled every frame sent before, and the events of its own threads that came
/// before the pong.
fn barrier(b: &saman::Blocking, hub: &Hub, n: u64) {
    barrier_slow(b, hub, n);
}

/// [`barrier`], and the oldest call in flight that its `pong` names.
fn barrier_slow(b: &saman::Blocking, hub: &Hub, n: u64) -> Option<SlowCall> {
    hub.send(&ping(n));
    hub.next(b, "a pong", pong(n))
}

/// The pump passes of the `serve` of runner folder ROOT so far.
fn passes_of(root: &Path) -> u64 {
    saman::lock(&super::PUMP_PASSES)
        .get(root)
        .copied()
        .unwrap_or(0)
}

/// The pump passes of the loop on ROOT once they stop coming, if they do within TRIES round trips: a pass is started by an
/// event, so after a few round trips the count holds still. The count counts the passes that have started: one that is
/// running with a word behind it is owed another when it ends, so the count rests only while no call is in flight (the
/// `pong` names the oldest), or a pass held by a slow disk or a loaded machine would be read as the last.
fn rested(b: &saman::Blocking, hub: &Hub, root: &Path, n: &mut u64, tries: u32) -> Option<u64> {
    let mut last = passes_of(root);
    let mut still = 0;
    for _ in 0..tries {
        *n += 1;
        let in_flight = barrier_slow(b, hub, *n).is_some();
        let now = passes_of(root);
        still = if now == last && !in_flight {
            still + 1
        } else {
            0
        };
        last = now;
        if still == 3 {
            return Some(last);
        }
    }
    None
}

/// The pump passes of the loop on ROOT once they stop coming. Bounded by time, not by round trips: a round trip takes
/// microseconds, and on a loaded machine one call is in flight for longer than hundreds of them. A loop that never rests
/// fails here.
fn settled(b: &saman::Blocking, hub: &Hub, root: &Path, n: &mut u64) -> u64 {
    skuld::wait_until(
        "the pump rests (a stable pass count and no call in flight)",
        20,
        || rested(b, hub, root, n, 200),
    )
}

/// The real loop with one running attempt j1 (its log has one line, it has no result), whose folder has told the loop all it
/// said so far: the hub, the runner's root, the attempt's folder, its grant, and the number of round trips used.
fn live_and_fenced(b: &saman::Blocking, d: &Path) -> (Hub, PathBuf, PathBuf, forseti::Grant, u64) {
    let runtime = d.join("run");
    eitri::fs::create_dir_all(b, &runtime).unwrap();
    let fake = Fake {
        ends: false,
        ..Fake::new(runtime)
    };
    let (calls, root) = (fake.calls.clone(), cfg(d).root);
    let hub = start(d, fake);
    hub.hello();
    hub.next(b, "the hello-ok", |f| {
        matches!(f, Frame::HelloOk { .. }).then_some(())
    });
    hub.send(&offer("j1"));
    let grant = hub.next(b, "the admit", |f| match f {
        Frame::Admit { grant, .. } => Some(*grant),
        _ => None,
    });
    hub.send(&Frame::Start {
        r: r("j1"),
        image: Some(TESTS_IMAGE.into()),
        env: vec![],
        net_hosts: vec![],
        net: vec![],
        pins: vec![],
        parser: String::new(),
    });
    let first = hub.next(b, "the first log chunk", |f| match f {
        Frame::Log { offset, bytes, .. } => Some((*offset, bytes.clone())),
        _ => None,
    });
    assert_eq!(first, (0, b"hello from the fake\n".to_vec()));
    // the folder's own words (what `serve` wrote there while it started the attempt) come from the watch's thread, which
    // the loop's ping does not wait for: a word still on its way would start a pass in the middle of the count below.
    // A file made here is the last of them: the kernel gives an inotify descriptor its events in the order they
    // happened, so when the thread has told the loop of this file, it has told it every word before it, and the pings
    // that follow end after the loop has taken them
    let dir = saman::lock(&calls).dirs[0].clone();
    eitri::replace_file(b, &dir.join("fence"), b"x").unwrap();
    assert!(
        super::watch::heard(&root, "fence", std::time::Duration::from_secs(20)),
        "the watch never told the loop of the fence"
    );
    (hub, root, dir, grant, 0)
}

/// [D] (the flake of the pass count, "a pass started with no change to read", 4 against 3) The count of passes that have
/// started holds still for three round trips while a pass is still running: a pass that the fence's word set off, held by
/// a slow disk or a loaded machine, has another word behind it that starts the next pass when it ends, so a count read
/// then is short by one. The held pass is made here: its log is a pipe, which its `open` waits on, and a file made
/// meanwhile is the word behind it. The count has not rested, and does when the pass ends and the next one has run.
#[test]
fn the_pump_has_not_rested_while_a_pass_is_running() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (hub, root, dir, _grant, mut n) = live_and_fenced(b, d.path());
        settled(b, &hub, &root, &mut n);
        // the log is a pipe now: the pass that its making sets off waits for a writer
        let log = dir.join(attempts::LOG);
        eitri::fs::remove_file(b, &log).unwrap();
        rustix::fs::mknodat(
            rustix::fs::CWD,
            &log,
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::from_raw_mode(0o600),
            0,
        )
        .unwrap();
        // the pass its making sets off is running, and held at the pipe: the loop's `pong` names it as the oldest call
        let mut held = false;
        for _ in 0..2000 {
            n += 1;
            let slow = barrier_slow(b, &hub, n);
            if slow.is_some_and(|s| s.label == "pump") {
                held = true;
                break;
            }
        }
        assert!(held, "no pass ran on the pipe");
        // a file made now is a word that is owed a pass
        let passes = passes_of(&root);
        eitri::replace_file(b, &dir.join("word"), b"x").unwrap();
        assert!(
            super::watch::heard(&root, "word", std::time::Duration::from_secs(20)),
            "the watch never told the loop of the word"
        );
        assert_eq!(
            rested(b, &hub, &root, &mut n, 20),
            None,
            "the pump rested with a pass running and a word behind it ({passes} passes)"
        );
        // the pass ends (a writer opens the pipe, the log is a file again for the pass its word owes, and the writer
        // closes the pipe)
        let w =
            rustix::fs::open(&log, rustix::fs::OFlags::WRONLY, rustix::fs::Mode::empty()).unwrap();
        eitri::fs::remove_file(b, &log).unwrap();
        eitri::replace_file(b, &log, b"hello from the fake\n").unwrap();
        drop(w);
        let after = settled(b, &hub, &root, &mut n);
        assert!(after > passes, "the owed pass ran: {after} after {passes}");
        hub.close(b);
    })
    .unwrap();
}

/// [D] (hub isolation, item 19; proof run 10i: a pass's own end started the next pass, 40k wakes a second with one
/// job) With the real loop and one running attempt: no pump pass starts while nothing changes (the loop takes many
/// events, `ping`s, meanwhile), one starts when its log grows and sends the new bytes, and its result ends it with the
/// `finished` frame.
#[test]
fn a_live_attempt_takes_a_pump_pass_only_when_its_folder_changes() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (hub, root, dir, grant, mut n) = live_and_fenced(b, d.path());
        let rest = settled(b, &hub, &root, &mut n);
        // many events, nothing changed: no pass
        for _ in 0..30 {
            n += 1;
            barrier(b, &hub, n);
        }
        assert_eq!(
            passes_of(&root),
            rest,
            "a pass started with no change to read"
        );
        // one line written: one pass, which sends it
        let mut f = eitri::open_append(b, &dir.join(attempts::LOG), None).unwrap();
        io::Write::write_all(&mut f, b"second line\n").unwrap();
        drop(f);
        let second = hub.next(b, "the second log chunk", |f| match f {
            Frame::Log { offset, bytes, .. } => Some((*offset, bytes.clone())),
            _ => None,
        });
        assert_eq!(second, (20, b"second line\n".to_vec()));
        assert_eq!(
            settled(b, &hub, &root, &mut n),
            rest + 1,
            "one write is one pass"
        );
        // its result is its end
        let fake_result = Fake::new(d.path().join("run")).passing(1, grant);
        fake_result.write(b, &dir).unwrap();
        hub.next(b, "the finished frame", |f| {
            matches!(f, Frame::Finished { .. }).then_some(())
        });
        hub.close(b);
    })
    .unwrap();
}

/// [D] (proof run ipf1: a passed build's `committed` waited minutes behind its end's book-keeping, and its consumers
/// stayed held) The hub hears an artifact build's `committed` frame while the book-keeping of its end (the removal of
/// the attempt's private caches, the sizes) is still held; `finished` follows when that ends.
#[test]
fn a_committed_artifact_is_heard_while_the_books_of_its_end_are_held() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, open, said) = gated(b, d.path(), "attempt-ended");
        let hub = start(d.path(), fake);
        hub.hello();
        hub.next(b, "the hello-ok", |f| {
            matches!(f, Frame::HelloOk { .. }).then_some(())
        });
        let mut spec = super::tests_spec();
        spec.derived.build = Some(forseti::ArtifactBuild {
            kind: "command".into(),
            key: forseti::ArtifactKey("a".repeat(64)),
            name: "tool".into(),
            steps: vec![vec!["make".into()]],
            keep: None,
            image: None,
        });
        hub.send(&Frame::Job {
            r: r("j1"),
            spec: Box::new(spec),
            priority: forseti::Priority::P3,
            expected: None,
            input_key: String::new(),
            head: None,
            est: super::warm_est(512),
        });
        hub.next(b, "the admit", |f| {
            matches!(f, Frame::Admit { .. }).then_some(())
        });
        hub.send(&Frame::Start {
            r: r("j1"),
            image: Some(TESTS_IMAGE.into()),
            env: vec![],
            net_hosts: vec![],
            net: vec![],
            pins: vec![],
            parser: String::new(),
        });
        heard(b, &said, "attempt-ended");
        let committed = hub.next_within(b, Duration::from_secs(5), |f| {
            matches!(f, Frame::Committed { .. }).then_some(())
        });
        assert!(
            committed.is_some(),
            "no `committed` frame while the end's book-keeping is held"
        );
        drop(open);
        hub.next(b, "the finished frame", |f| {
            matches!(f, Frame::Finished { .. }).then_some(())
        });
        hub.close(b);
    })
    .unwrap();
}

/// [D] (proof ipf9: two artifact commits of 10 minutes each held both threads of the end's class; four passed jobs kept
/// their reservations and the queue placed nothing) While every artifact commit is held, the end of a job that builds
/// no artifact still goes through: its `finished` frame frees its reservation.
#[test]
fn a_job_ends_while_two_artifact_commits_are_held() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, open, said) = gated(b, d.path(), "artifact-commit");
        let hub = start(d.path(), fake);
        hub.hello();
        hub.next(b, "the hello-ok", |f| {
            matches!(f, Frame::HelloOk { .. }).then_some(())
        });
        let run = |job: &str, artifact: bool| {
            let mut spec = super::tests_spec();
            if artifact {
                spec.derived.build = Some(forseti::ArtifactBuild {
                    kind: "command".into(),
                    key: forseti::ArtifactKey(job.repeat(64)[..64].to_string()),
                    name: job.into(),
                    steps: vec![vec!["make".into()]],
                    keep: None,
                    image: None,
                });
            }
            hub.send(&Frame::Job {
                r: r(job),
                spec: Box::new(spec),
                priority: forseti::Priority::P3,
                expected: None,
                input_key: String::new(),
                head: None,
                est: super::warm_est(512),
            });
            hub.next(b, "the admit", |f| {
                matches!(f, Frame::Admit { r, .. } if r.job == job).then_some(())
            });
            hub.send(&Frame::Start {
                r: r(job),
                image: Some(TESTS_IMAGE.into()),
                env: vec![],
                net_hosts: vec![],
                net: vec![],
                pins: vec![],
                parser: String::new(),
            });
        };
        run("a", true);
        run("b", true);
        heard(b, &said, "artifact-commit");
        heard(b, &said, "artifact-commit");
        run("c", false);
        let finished = hub.next_within(b, Duration::from_secs(5), |f| {
            matches!(f, Frame::Finished { r, .. } if r.job == "c").then_some(())
        });
        assert!(
            finished.is_some(),
            "a job that builds no artifact did not end behind two held artifact commits"
        );
        drop(open);
        hub.close(b);
    })
    .unwrap();
}

/// [D] (install proof of 2026-12-15: a conformance job ended `infra: killed`, "the attempt's unit ended without a
/// result") A look at an attempt's unit that fails is no word that the unit ended: the attempt stays running with no
/// result; the next look that says the unit is down ends it as killed.
#[test]
fn a_failed_look_at_the_unit_does_not_end_the_attempt() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let runtime = d.path().join("run");
        eitri::fs::create_dir_all(b, &runtime).unwrap();
        let fake = Fake {
            ends: false,
            ..Fake::new(runtime)
        };
        let (calls, look_fails, up) =
            (fake.calls.clone(), fake.look_fails.clone(), fake.up.clone());
        let hub = start(d.path(), fake);
        hub.hello();
        hub.next(b, "the hello-ok", |f| {
            matches!(f, Frame::HelloOk { .. }).then_some(())
        });
        hub.send(&offer("j1"));
        hub.next(b, "the admit", |f| {
            matches!(f, Frame::Admit { .. }).then_some(())
        });
        hub.send(&Frame::Start {
            r: r("j1"),
            image: Some(TESTS_IMAGE.into()),
            env: vec![],
            net_hosts: vec![],
            net: vec![],
            pins: vec![],
            parser: String::new(),
        });
        hub.next(b, "the first log chunk", |f| {
            matches!(f, Frame::Log { .. }).then_some(())
        });
        let dir = saman::lock(&calls).dirs[0].clone();
        // the unit is gone and the look at it fails
        *saman::lock(&look_fails) = true;
        saman::lock(&up).clear();
        let mut f = eitri::open_append(b, &dir.join(attempts::LOG), None).unwrap();
        io::Write::write_all(&mut f, b"second line\n").unwrap();
        drop(f);
        hub.next(b, "the second log chunk", |f| {
            matches!(f, Frame::Log { .. }).then_some(())
        });
        barrier(b, &hub, 1);
        assert!(
            hub.next_within(b, Duration::from_millis(300), |f| {
                matches!(f, Frame::Finished { .. }).then_some(())
            })
            .is_none(),
            "a failed look at the unit ended the attempt"
        );
        assert!(
            !eitri::fs::present(b, dir.join(crate::jobs::result::RESULT)),
            "a result was written for a unit nobody saw end"
        );
        // the look answers: the unit is down
        *saman::lock(&look_fails) = false;
        let mut f = eitri::open_append(b, &dir.join(attempts::LOG), None).unwrap();
        io::Write::write_all(&mut f, b"third line\n").unwrap();
        drop(f);
        let infra = hub.next(b, "the finished frame", |f| match f {
            Frame::Finished { result, .. } => Some(result["infra"].as_str().map(String::from)),
            _ => None,
        });
        assert_eq!(infra.as_deref(), Some("infra: killed"));
        hub.close(b);
    })
    .unwrap();
}

/// [D] (batch 8) A pressure event of the platform is a look at the machine with no timer: an idle runner that armed a
/// trigger sends its `state` after the hello, then none until the kernel's event comes; the event, with the stall it
/// stands for in the counter, makes one.
#[test]
fn a_pressure_event_makes_the_runner_send_a_state() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let runtime = d.path().join("run");
        eitri::fs::create_dir_all(b, &runtime).unwrap();
        let fake = Fake::new(runtime);
        saman::lock(&fake.calls).psi_trigger = true;
        // short of memory: with memory free, its pressure changes no state
        *saman::lock(&fake.avail_mib) = 900;
        let wake = fake.pressure_wake.clone();
        let calls = fake.calls.clone();
        let hub = start(d.path(), fake);
        hub.hello();
        let state = |f: &Frame| matches!(f, Frame::State { .. }).then_some(());
        hub.next(b, "the state of the hello", state);
        assert!(
            hub.next_within(b, Duration::from_secs(3), state).is_none(),
            "an idle runner with a trigger sends no state on a timer"
        );
        // 20 % of a window stalled outside the work slice, over the hold target: the event's look says it (the system's
        // file alone is no signal, Task 16b; the trigger stays on it)
        {
            let mut c = saman::lock(&calls);
            c.read.mem_some_system_us = 400_000;
            c.read.mem_some_system_slice_us = 400_000;
        }
        let fired = saman::lock(&wake).as_ref().map(|w| w());
        assert_eq!(fired, Some(true), "serve armed the trigger");
        hub.next(b, "the state after the pressure event", state);
        hub.close(b);
    })
    .unwrap();
}

/// [D] (allocator design 5.5) A change of the machine's sessions is a `ready` with the new mode, at once and with no
/// timer: the hello's `ready` says away; a person's active session makes the next one say present; a lock makes the one
/// after it say away; an event that changes nothing sends none.
#[test]
fn a_presence_change_reaches_the_ready_frame() {
    use jord::sessions::{Seen, Session};
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let runtime = d.path().join("run");
        eitri::fs::create_dir_all(b, &runtime).unwrap();
        let fake = Fake::new(runtime);
        // a trigger is armed, so `ready` has no timer: only an event sends it
        saman::lock(&fake.calls).psi_trigger = true;
        let wake = fake.presence_wake.clone();
        let hub = start(d.path(), fake);
        hub.hello_as(forseti::MachineRole::Shared);
        // the state that says MODE (the hello says more than one state before the look is read)
        let says = |want: forseti::ceiling::Mode| {
            move |f: &Frame| match f {
                Frame::State { frame, .. } => (frame.mode == want).then_some(()),
                _ => None,
            }
        };
        hub.next(
            b,
            "the state of the hello",
            says(forseti::ceiling::Mode::Away),
        );
        let session = |locked: bool| Seen {
            sessions: vec![Session {
                id: "2".into(),
                seat: Some("seat0".into()),
                tty: Some("tty2".into()),
                active: true,
                idle: false,
                locked,
            }],
        };
        let tell = |seen: Seen| saman::lock(&wake).as_ref().map(|w| w(seen));
        assert_eq!(tell(session(false)), Some(true), "serve armed the source");
        hub.next(
            b,
            "the state of a person's session",
            says(forseti::ceiling::Mode::Present),
        );
        // the hold of one window that a change of mode makes ends by itself: the state that fills again
        hub.next(b, "the end of the mode change's hold", |f| match f {
            Frame::State { frame, .. } => (frame.mode == forseti::ceiling::Mode::Present
                && frame.state == forseti::control::State::Fill)
                .then_some(()),
            _ => None,
        });
        // the same mode again: no state, no timer
        tell(session(false));
        assert!(
            hub.next_within(
                b,
                Duration::from_secs(3),
                says(forseti::ceiling::Mode::Present)
            )
            .is_none(),
            "a session event that changes no mode sends no state"
        );
        tell(session(true));
        hub.next(
            b,
            "the state of the lock",
            says(forseti::ceiling::Mode::Away),
        );
        hub.close(b);
    })
    .unwrap();
}

/// [D] (allocator design 5.4) The pool's cgroup writes run off the event loop: while a property write is held at the gate,
/// a `ping` gets its `pong` within 200 ms, and the `hello-ok` was told before the write ended.
#[test]
fn pool_writes_run_off_the_event_thread() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, open, said) = gated(b, d.path(), "set-properties");
        let hub = start(d.path(), fake);
        hub.hello();
        heard(b, &said, "set-properties");
        hub.next(b, "the hello-ok", |f| {
            matches!(f, Frame::HelloOk { .. }).then_some(())
        });
        hub.send(&ping(9));
        assert!(
            hub.next_within(b, Duration::from_millis(200), pong(9))
                .is_some(),
            "no pong within 200 ms while a property write is held"
        );
        drop(open);
        hub.close(b);
    })
    .unwrap();
}

/// [D] A unit of the view table that the wrapper never started ran with no view: it is a view failure, so it gets no record.
/// A unit with one seen program is none (the tool's own filter left the other out). The result says that it had views.
#[test]
fn a_unit_that_the_view_program_never_started_is_a_view_failure() {
    use forseti::unitkey::{ProgramKind, UnitView};
    use jord::viewtable::{MountClasses, SEEN_FOLDER, TABLE_FOLDER, entry_name, write_table};
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let classes = MountClasses {
            tree: "/work".into(),
            out_root: "/out".into(),
            git: vec![],
            hidden: vec![],
            scratch: vec![],
            skip_args: vec![],
        };
        let program = |unit: &str, path: &str| hofr::ProgramDigest {
            unit: unit.into(),
            kind: ProgramKind::Test,
            path: path.into(),
            sha256: "ab".repeat(32),
        };
        let view = |unit: &str| UnitView {
            unit: unit.into(),
            ..UnitView::default()
        };
        write_table(
            b,
            &d.path().join(TABLE_FOLDER),
            &classes,
            &[view("a"), view("b")],
            &[
                program("a", "a-1"),
                program("a", "a-2"),
                program("b", "b-1"),
            ],
        )
        .unwrap();
        let seen = d.path().join(SEEN_FOLDER);
        eitri::fs::create_dir_all(b, &seen).unwrap();
        let start = |exe: &str| {
            eitri::replace_file(b, &seen.join(entry_name(Path::new(exe))), b"{}").unwrap();
        };
        let result = || {
            let mut result = serde_json::json!({ "rows": [] });
            super::pump::add_view_failures(b, d.path(), &mut result);
            result
        };
        start("/out/a-1");
        assert_eq!(
            result(),
            serde_json::json!({ "rows": [], "views": true, "view_failures": [{
                "unit": "b",
                "step": "start",
                "error": "no program of the unit was started through the view program",
            }] })
        );
        start("/out/b-1");
        assert_eq!(result(), serde_json::json!({ "rows": [], "views": true }));
    })
    .unwrap();
}

/// [D] (unit keys, batch 7) The views that the wrapper could not make in an attempt reach its result as `view_failures`,
/// by unit; a file that is no record is left out; an attempt with no failures has none.
#[test]
fn the_view_failures_of_an_attempt_reach_its_result() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let mut result = serde_json::json!({ "rows": [] });
        super::pump::add_view_failures(b, d.path(), &mut result);
        assert!(
            result.get("view_failures").is_none(),
            "no folder, no failures"
        );
        let folder = d.path().join(jord::viewtable::FAILURES_FOLDER);
        eitri::fs::create_dir_all(b, &folder).unwrap();
        for (unit, step) in [("b", "mount"), ("a", "seal")] {
            let f = jord::viewtable::ViewFailure {
                unit: unit.into(),
                step: step.into(),
                error: "EPERM".into(),
            };
            eitri::replace_file(
                b,
                &folder.join(jord::viewtable::failure_name(unit)),
                serde_json::to_string(&f).unwrap().as_bytes(),
            )
            .unwrap();
        }
        eitri::replace_file(b, &folder.join("junk.json"), b"not a record").unwrap();
        super::pump::add_view_failures(b, d.path(), &mut result);
        assert_eq!(
            result["view_failures"],
            serde_json::json!([
                {"unit": "a", "step": "seal", "error": "EPERM"},
                {"unit": "b", "step": "mount", "error": "EPERM"},
            ])
        );
    })
    .unwrap();
}
