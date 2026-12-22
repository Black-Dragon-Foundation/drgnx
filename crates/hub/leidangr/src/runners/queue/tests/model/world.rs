//! The runner model's world (prevention D, batch D2; `docs/develop/testing.md`, "The runner model"): the real queue owner
//! over `DIR/jobs.db`, two real `serve`s driven by hand on the fake platform, the model network between them (one FIFO
//! queue for each link and direction), one virtual clock and a trace of every op and every frame.
//!
//! The driver owns every order: a frame moves only by a `Deliver` op, a blocking call of a `serve` ends only by a
//! `RunCall` or `RefuseCall` op, and the clock moves only by an `Advance` op or in the calm suffix. After each op the world
//! comes to rest (each process takes what the op gave it, nothing crosses the network) and the invariants are checked.

use super::super::*;
use sleipnir::proto::FrameReader;
use sleipnir::serve::platform::fake::{Fake, Up};
use sleipnir::serve::{Config, Hand};
use std::collections::VecDeque;
use std::io::Write;

/// The runners of the world.
pub const RUNNERS: [&str; 2] = ["r1", "r2"];

/// The hub's clock at the world's start, seconds since the epoch.
pub const T0: u64 = 1_800_000_000;

/// What a `serve` wrote: frames for the hub, read by the world after each step.
#[derive(Clone, Default)]
pub struct Out(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl Write for Out {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        saman::lock(&self.0).extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Out {
    /// The frames written since the last call.
    fn take(&self) -> Vec<Frame> {
        let bytes = std::mem::take(&mut *saman::lock(&self.0));
        let mut r = FrameReader::new(&bytes[..]);
        let mut v = vec![];
        while let Ok(Some(f)) = r.read() {
            v.push(f);
        }
        v
    }
}

/// One runner: its `serve` (none while it is down), the fake machine's units (they outlive a `serve`), the link's two
/// FIFO queues and the model network's end of the hub's wired session (none while the link is cut).
pub struct Runner {
    pub name: &'static str,
    pub root: std::path::PathBuf,
    pub up: Up,
    pub hand: Option<Hand<Out>>,
    pub out: Out,
    pub wire: Option<mpsc::UnboundedReceiver<Frame>>,
    pub to_runner: VecDeque<Frame>,
    pub to_hub: VecDeque<Frame>,
}

/// The world: the queue, its runners, the clock and the trace.
pub struct World {
    pub dir: tempfile::TempDir,
    pub q: TestQueue,
    _rx: mpsc::UnboundedReceiver<LinkEvent>,
    pub runners: Vec<Runner>,
    pub clock: stund::Manual,
    /// Seconds since T0 on the virtual clock.
    pub at: u64,
    /// The jobs the user submitted, in order, and whether the user stopped each.
    pub jobs: Vec<(String, bool)>,
    pub trace: Vec<String>,
}

impl World {
    /// A fresh world: an empty `jobs.db`, both runners up and linked, at rest.
    pub fn new(b: &saman::Blocking, clock: stund::Manual) -> World {
        let dir = tempfile::tempdir().unwrap();
        let (q, rx) = test_queue(b, dir.path(), None, true);
        let mut w = World {
            q,
            _rx: rx,
            runners: vec![],
            clock,
            at: 0,
            jobs: vec![],
            trace: vec![],
            dir,
        };
        for name in RUNNERS {
            let root = w.dir.path().join(name);
            eitri::fs::create_dir_all(b, root.join("run")).unwrap();
            prove(&w.q, name);
            w.runners.push(Runner {
                name,
                root,
                up: Up::default(),
                hand: None,
                out: Out::default(),
                wire: None,
                to_runner: VecDeque::new(),
                to_hub: VecDeque::new(),
            });
        }
        for i in 0..w.runners.len() {
            w.dial(b, i, true);
        }
        w.rest();
        w
    }

    /// The hub's clock now, seconds since the epoch.
    pub fn now(&self) -> u64 {
        T0 + self.at
    }

    /// Runner I's `serve` started (over its root and the fake's units, which a restart keeps) and its link dialled: a new
    /// wired session (the first one adds the runner; later ones relink it).
    pub fn dial(&mut self, b: &saman::Blocking, i: usize, first: bool) {
        let r = &mut self.runners[i];
        if r.hand.is_none() {
            let fake = Fake {
                up: r.up.clone(),
                ..Fake::healthy(r.root.join("run"))
            };
            let cfg = Config {
                root: r.root.join("root"),
                prefix: r.name.into(),
                hub_id: "h".into(),
                name: r.name.into(),
                watchdog: None,
                allow: Default::default(),
                io_pct: None,
                island: None,
                features: vec![],
                exe: None,
                light: true,
            };
            r.out = Out::default();
            r.hand = Some(Hand::start(b, cfg, r.out.clone(), Box::new(fake)).unwrap());
        }
        let (tx, wire) = mpsc::unbounded_channel();
        r.wire = Some(wire);
        r.to_runner.clear();
        let session = Session::wired(r.name, tx);
        if first {
            self.q.add_runner_on_owner(remote(r.name, 600), session);
        } else {
            self.q.relink_on_owner(remote(r.name, 600), session);
        }
        self.trace.push(format!("dial {}", r.name));
    }

    /// Runner I's link cut: both queues lost, the hub told `Lost`, and its `serve` ends (it sees the end of its input);
    /// the fake's units stay.
    pub fn cut(&mut self, b: &saman::Blocking, i: usize) {
        let now = self.now();
        let r = &mut self.runners[i];
        if r.wire.is_none() {
            return;
        }
        r.wire = None;
        r.to_runner.clear();
        r.to_hub.clear();
        if let Some(h) = r.hand.take() {
            h.end(b);
        }
        let name = r.name.to_string();
        self.trace.push(format!("cut {name}"));
        self.q.on_link(
            LinkEvent::Lost {
                runner: name,
                why: "the model's cut".into(),
            },
            now,
        );
    }

    /// N frames of runner I's link moved in direction TO_RUNNER (true: hub to runner), each taken as its process takes
    /// it (a frame to `serve` is followed by the loop's tick).
    pub fn deliver(&mut self, b: &saman::Blocking, i: usize, to_runner: bool, n: usize) {
        for _ in 0..n {
            let now = self.now();
            let r = &mut self.runners[i];
            if to_runner {
                let Some(f) = r.to_runner.pop_front() else {
                    return;
                };
                self.trace.push(format!("{} <- {}", r.name, frame_name(&f)));
                let Some(h) = r.hand.as_mut() else {
                    return;
                };
                if !(h.frame(b, f) && h.tick(b)) {
                    self.cut(b, i);
                    return;
                }
            } else {
                let Some(f) = r.to_hub.pop_front() else {
                    return;
                };
                self.trace.push(format!("{} -> {}", r.name, frame_name(&f)));
                let name = r.name.to_string();
                let link = link_of(&self.q, &name);
                self.q.on_link(
                    LinkEvent::Frame {
                        runner: name,
                        link,
                        frame: f,
                    },
                    now,
                );
            }
            self.rest();
        }
    }

    /// Runner I's oldest waiting call run (true) or refused (false); none waits: nothing.
    pub fn call(&mut self, b: &saman::Blocking, i: usize, nth: usize, run: bool) {
        let r = &mut self.runners[i];
        let Some(h) = r.hand.as_mut() else {
            return;
        };
        let pending = h.pending_calls();
        if pending.is_empty() {
            return;
        }
        let c = &pending[nth % pending.len()];
        self.trace.push(format!(
            "{} {} {}",
            r.name,
            if run { "runs" } else { "refuses" },
            c.label
        ));
        let go = if run {
            h.run_call(b, c.id)
        } else {
            h.refuse_call(b, c.id)
        };
        if !go {
            self.cut(b, i);
        }
        self.rest();
    }

    /// The clock moved by SECS, deadline by deadline: the queue's next due time and each `serve`'s tick fire in order, and
    /// each live link carries the hub's ping at its period (the wired session has no writer task to send it).
    pub fn advance(&mut self, b: &saman::Blocking, secs: u64) {
        let ping = forseti::sizing::Link::default().ping_s;
        let end = self.at + secs;
        while self.at < end {
            let due = self
                .q
                .next_due_on_owner(self.now())
                .map(|t| t.saturating_sub(T0).max(self.at + 1));
            let step = due.unwrap_or(end).min(end).min(self.at + ping);
            self.clock
                .advance(std::time::Duration::from_secs(step - self.at));
            self.at = step;
            self.trace.push(format!("at {}", self.at));
            self.q.due(self.now());
            for i in 0..self.runners.len() {
                let r = &mut self.runners[i];
                if r.wire.is_some() && self.at.is_multiple_of(ping) {
                    r.to_runner.push_back(Frame::Ping {
                        at: T0 + self.at,
                        ms: 0,
                    });
                }
                if let Some(h) = r.hand.as_mut()
                    && !h.tick(b)
                {
                    self.cut(b, i);
                }
            }
            self.rest();
        }
    }

    /// Rest: the owner ends every batch the step made, and what each process sent waits in its link's queue. Nothing
    /// crosses the network here.
    pub fn rest(&mut self) {
        let now = self.now();
        self.q.tick(now);
        for r in &mut self.runners {
            if let Some(wire) = r.wire.as_mut() {
                while let Ok(f) = wire.try_recv() {
                    r.to_runner.push_back(f);
                }
            }
            if r.hand.is_some() {
                r.to_hub.extend(r.out.take());
            }
        }
    }

    /// The calm suffix: every runner dialled, every call run and every frame delivered until nothing moves; then the clock
    /// goes on deadline by deadline to BOUND seconds, the network drained at each step.
    pub fn calm(&mut self, b: &saman::Blocking, bound: u64) {
        for i in 0..self.runners.len() {
            if self.runners[i].wire.is_none() {
                self.dial(b, i, false);
                self.rest();
            }
        }
        let end = self.at + bound;
        loop {
            self.drain(b);
            if self.at >= end {
                break;
            }
            self.advance(b, (end - self.at).min(10));
        }
    }

    /// Every frame delivered and every call run until nothing moves (bounded: a world that never comes to rest fails).
    pub fn drain(&mut self, b: &saman::Blocking) {
        for _ in 0..1000 {
            let mut moved = false;
            for i in 0..self.runners.len() {
                let r = &self.runners[i];
                let calls = r
                    .hand
                    .as_ref()
                    .is_some_and(|h| !h.pending_calls().is_empty());
                if !r.to_runner.is_empty() {
                    self.deliver(b, i, true, 1);
                    moved = true;
                } else if !r.to_hub.is_empty() {
                    self.deliver(b, i, false, 1);
                    moved = true;
                } else if calls {
                    self.call(b, i, 0, true);
                    moved = true;
                }
            }
            if !moved {
                return;
            }
        }
        panic!("the world never came to rest:\n{}", self.trace.join("\n"));
    }
}

/// A frame's kind for the trace (`t` of its JSON).
pub fn frame_name(f: &Frame) -> String {
    serde_json::to_value(f)
        .ok()
        .and_then(|v| v.get("t").and_then(|t| t.as_str()).map(str::to_owned))
        .unwrap_or_else(|| "?".into())
}
