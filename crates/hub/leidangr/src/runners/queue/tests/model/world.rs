//! The runner model's world (prevention D, batch D2; `docs/develop/testing.md`, "The runner model"): the real queue owner
//! over `DIR/jobs.db`, two real `serve`s driven by hand on the fake platform, the model network between them (one FIFO
//! queue for each link and direction), one virtual clock and a trace of every op and every frame.
//!
//! The driver owns every order: a frame moves only by a `Deliver` op, a blocking call of a `serve` ends only by a
//! `RunCall` or `RefuseCall` op, and the clock moves only by an `Advance` op or in the calm suffix. After each op the world
//! comes to rest (each process takes what the op gave it, nothing crosses the network) and the invariants are checked.

use super::super::*;
use crate::runners::attempts::StopSent;
use hofr::FrameReader;
use sleipnir::serve::platform::fake::{Calls, Fake, Shared, Up};
use sleipnir::serve::{Config, Hand, HandEvent, attempts};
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
    /// What the fake machine was asked (it outlives a `serve` too).
    pub calls: Shared<Calls>,
    pub hand: Option<Hand<Out>>,
    pub out: Out,
    pub wire: Option<mpsc::UnboundedReceiver<Frame>>,
    pub to_runner: VecDeque<Frame>,
    pub to_hub: VecDeque<Frame>,
    /// When the hub's side of this link sent its last ping, seconds since T0 (its start counts as one): each link has its
    /// own period, as a live session's writer has.
    pub pinged: u64,
}

/// What a restart must keep: each job's phase on the hub, and each attempt record on each runner, by path.
pub type Snapshot = (Vec<String>, Vec<(String, String)>);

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
    /// The attempts that a runner may still have beside the job's next one (runner, job, attempt): when the hub offered the
    /// next one there, its whole wait for the end of the stopped one had passed with no word.
    pub let_go: BTreeSet<(&'static str, String, u32)>,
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
            let_go: BTreeSet::new(),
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
                calls: Shared::default(),
                hand: None,
                out: Out::default(),
                wire: None,
                to_runner: VecDeque::new(),
                to_hub: VecDeque::new(),
                pinged: 0,
            });
            // the machine wakes `serve` on its pressure, so `serve` says its state and pulls as on a live machine
            saman::lock(&w.runners[w.runners.len() - 1].calls).psi_trigger = true;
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

    /// Runner I's `serve` started with no link yet, over its root and the fake's units (a restart keeps both). A `serve`
    /// that runs: nothing.
    fn serve_start(&mut self, b: &saman::Blocking, i: usize) {
        let r = &mut self.runners[i];
        if r.hand.is_none() {
            // a launched attempt runs on until an op (or the calm suffix) ends its unit
            let fake = Fake {
                up: r.up.clone(),
                calls: r.calls.clone(),
                ends: false,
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
            r.to_hub.clear();
            r.hand = Some(Hand::start(b, cfg, r.out.clone(), Box::new(fake)).unwrap());
        }
    }

    /// Runner I's `serve` ended, its link not looked at.
    fn serve_end(&mut self, b: &saman::Blocking, i: usize) {
        let r = &mut self.runners[i];
        r.to_hub.clear();
        if let Some(h) = r.hand.take() {
            h.end(b);
        }
    }

    /// Runner I's `serve` started, if it is down, and its link dialled: a new wired session (the first one adds the
    /// runner; later ones relink it).
    pub fn dial(&mut self, b: &saman::Blocking, i: usize, first: bool) {
        self.serve_start(b, i);
        let r = &mut self.runners[i];
        let (tx, wire) = mpsc::unbounded_channel();
        r.wire = Some(wire);
        r.pinged = self.at;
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
        let name = r.name.to_string();
        self.serve_end(b, i);
        self.trace.push(format!("cut {name}"));
        self.q.on_link(
            LinkEvent::Lost {
                runner: name,
                why: "the model's cut".into(),
            },
            now,
        );
    }

    /// Runner I's `serve` restarted twice at once with no link between, then its link dialled: what the first start left
    /// and what the second left. With no link neither start hears of new work, so what they differ in is the restart's own.
    pub fn serve_restart(&mut self, b: &saman::Blocking, i: usize) -> (Snapshot, Snapshot) {
        self.trace.push(format!("restart {}", self.runners[i].name));
        self.cut(b, i);
        self.serve_end(b, i);
        let mut left = || {
            self.serve_end(b, i);
            self.serve_start(b, i);
            self.rest();
            self.snapshot(b)
        };
        let both = (left(), left());
        self.dial(b, i, false);
        self.rest();
        both
    }

    /// The hub restarted twice at once over its one `jobs.db`: every link is cut (each `serve` sees the end of its input),
    /// the owner and the writer end, a new queue opens the store and restores it. What the first restart left and what the
    /// second left; the runners are known again and wait for a dial.
    pub fn hub_restart(&mut self, b: &saman::Blocking) -> (Snapshot, Snapshot) {
        self.trace.push("hub restart".into());
        for i in 0..self.runners.len() {
            self.cut(b, i);
        }
        self.rest();
        let mut left = || {
            assert!(self.q.end(b).is_some(), "the old queue ended");
            let (q, rx) = test_queue_unrestored(b, self.dir.path(), None, false);
            q.sync_clock(self.now());
            let alive = std::iter::once("xbusy".to_string()).collect();
            let restored =
                super::super::super::hand::block(q.restore_owned(Kept::default(), alive));
            assert!(restored.is_ok(), "the hub's restore: {restored:?}");
            self.q = q;
            self._rx = rx;
            self.rest();
            self.snapshot(b)
        };
        let both = (left(), left());
        for i in 0..self.runners.len() {
            prove(&self.q, self.runners[i].name);
            self.dial(b, i, true);
        }
        self.rest();
        both
    }

    /// The attempts whose units are up on runner I, in launch order: the folder and the attempt of each.
    fn running(&self, i: usize) -> Vec<(std::path::PathBuf, (String, u32))> {
        let r = &self.runners[i];
        let up = saman::lock(&r.up).clone();
        let mut v: Vec<(std::path::PathBuf, (String, u32))> = vec![];
        for d in saman::lock(&r.calls).dirs.iter().rev() {
            let Some((job, n)) = d
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.rsplit_once('.'))
                .and_then(|(job, n)| Some((job.to_string(), n.parse().ok()?)))
            else {
                continue;
            };
            // a unit is named by its job: the newest folder of the job is the one that runs
            if up.contains(&format!("fake-{job}")) && !v.iter().any(|(_, k)| k.0 == job) {
                v.push((d.clone(), (job, n)));
            }
        }
        v.reverse();
        v
    }

    /// The attempts that runner I holds and that have not ended, by its own records: the numbers of each job's.
    pub fn live(&self, b: &saman::Blocking, i: usize) -> BTreeMap<String, BTreeSet<u32>> {
        use forseti::attempt::Phase as P;
        let mut v: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();
        let Ok(dirs) = eitri::fs::read_dir(b, self.runners[i].root.join("root").join("jobs"))
        else {
            return v;
        };
        for d in dirs.flatten() {
            let Ok(meta) = attempts::read_meta(b, &d.path()) else {
                continue;
            };
            if matches!(
                meta.record.phase,
                P::Admitted { .. } | P::Started { .. } | P::Held { .. } | P::Cancelling { .. }
            ) {
                v.entry(meta.r.job).or_default().insert(meta.r.attempt);
            }
        }
        v
    }

    /// Runner I's unit of attempt KEY is gone and the OS says so.
    fn unit_down(&mut self, b: &saman::Blocking, i: usize, key: (String, u32)) {
        let r = &mut self.runners[i];
        saman::lock(&r.up).remove(&format!("fake-{}", key.0));
        if let Some(h) = r.hand.as_mut()
            && !(h.event(b, HandEvent::UnitChanged(vec![key])) && h.tick(b))
        {
            self.cut(b, i);
        }
        self.rest();
    }

    /// Runner I's NTH running attempt ends: its job-exec writes its result (PASS or red), or it dies with none, and its unit
    /// goes down. One whose processes are frozen cannot end: nothing. Whether one ended.
    pub fn unit_ends(
        &mut self,
        b: &saman::Blocking,
        i: usize,
        nth: usize,
        result: Option<bool>,
    ) -> bool {
        let r = &self.runners[i];
        let frozen = saman::lock(&r.calls).frozen.clone();
        let mut running = self.running(i);
        running.retain(|(_, k)| !frozen.contains(&k.0));
        if running.is_empty() {
            return false;
        }
        let (dir, key) = running.swap_remove(nth % running.len());
        // a canary's id ends with a part of its nonce, which is random as every nonce is: the trace leaves it out
        let id = if crate::runners::queue::is_canary(&key.0) {
            "canary"
        } else {
            &key.0
        };
        self.trace.push(format!(
            "{} unit {id}.{} {}",
            r.name,
            key.1,
            match result {
                Some(true) => "passes",
                Some(false) => "ends red",
                None => "dies",
            }
        ));
        if let Some(pass) = result
            && let Ok(meta) = attempts::read_meta(b, &dir)
        {
            let mut done = Fake::healthy(r.root.join("run")).passing(key.1, meta.grant);
            if !pass {
                done.verdict = forseti::Verdict::Red;
            }
            done.write(b, &dir).unwrap();
        }
        self.unit_down(b, i, key);
        true
    }

    /// The units runner I killed since the last look go down, as the OS ends them.
    fn killed_down(&mut self, b: &saman::Blocking, i: usize) {
        let killed = std::mem::take(&mut saman::lock(&self.runners[i].calls).killed);
        for (_, key) in self.running(i) {
            if killed.contains(&key.0) {
                self.unit_down(b, i, key);
            }
        }
    }

    /// Each job's phase on the hub and each attempt record on each runner now.
    pub fn snapshot(&self, b: &saman::Blocking) -> Snapshot {
        let phases = self
            .jobs
            .iter()
            .map(|(id, _)| format!("{id}: {:?}", self.q.job_on_owner(id).map(|j| j.phase)))
            .collect();
        let mut records = vec![];
        for r in &self.runners {
            let jobs = r.root.join("root").join("jobs");
            let Ok(dirs) = eitri::fs::read_dir(b, &jobs) else {
                continue;
            };
            let mut names: Vec<_> = dirs.flatten().map(|e| e.path()).collect();
            names.sort();
            for d in names {
                if let Ok(text) = eitri::fs::read_to_string(b, d.join("attempt.json")) {
                    records.push((d.display().to_string(), text));
                }
            }
        }
        (phases, records)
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
        self.killed_down(b, i);
    }

    /// The clock moved by SECS, deadline by deadline: the queue's next due time and each `serve`'s tick fire in order, and
    /// each live link carries the hub's ping at its own period since it was dialled (the wired session has no writer task
    /// to send it).
    pub fn advance(&mut self, b: &saman::Blocking, secs: u64) {
        let ping = forseti::sizing::Link::default().ping_s;
        let end = self.at + secs;
        while self.at < end {
            let due = self
                .q
                .next_due_on_owner(self.now())
                .map(|t| t.saturating_sub(T0).max(self.at + 1));
            let next_ping = self
                .runners
                .iter()
                .filter(|r| r.wire.is_some())
                .map(|r| (r.pinged + ping).max(self.at + 1))
                .min();
            let step = due
                .into_iter()
                .chain(next_ping)
                .fold(end, std::cmp::Ord::min);
            self.clock
                .advance(std::time::Duration::from_secs(step - self.at));
            self.at = step;
            self.trace.push(format!("at {}", self.at));
            self.q.due(self.now());
            for i in 0..self.runners.len() {
                let r = &mut self.runners[i];
                if r.wire.is_some() && self.at >= r.pinged + ping {
                    r.pinged = self.at;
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
                    if let Frame::Job { r: offer, .. } = &f {
                        let job = offer.job.clone();
                        let of = self.q.core(move |st| st.attempts.of(&job));
                        let over = of
                            .iter()
                            .filter(|(_, a)| a.runner == r.name && a.stop == Some(StopSent::Over));
                        self.let_go
                            .extend(over.map(|(n, _)| (r.name, offer.job.clone(), *n)));
                    }
                    r.to_runner.push_back(f);
                }
            }
            if r.hand.is_some() {
                r.to_hub.extend(r.out.take());
            }
        }
    }

    /// The calm suffix: no fault is left (a freeze and a thaw work), the user resumes every job that is paused, and the
    /// clock goes on deadline by deadline to BOUND seconds. At each step, the last one too, a runner with no link is dialled
    /// (as the hub's dialer does at any time), every call is run, every frame is delivered and every unit passes, until
    /// nothing moves.
    pub fn calm(&mut self, b: &saman::Blocking, bound: u64) {
        for r in &self.runners {
            let mut c = saman::lock(&r.calls);
            c.pause_fails = false;
            c.unpause_fails = false;
        }
        for (id, _) in &self.jobs {
            // a job that is not paused refuses it, and stays as it is
            let resumed = self.q.resume_on_owner(id, self.now()).is_ok();
            self.trace.push(format!("resume {id}: {resumed}"));
        }
        self.rest();
        let end = self.at + bound;
        loop {
            for _ in 0..100 {
                for i in 0..self.runners.len() {
                    if self.runners[i].wire.is_none() {
                        self.dial(b, i, false);
                        self.rest();
                    }
                }
                self.drain(b);
                let mut ended = false;
                for i in 0..self.runners.len() {
                    ended |= self.unit_ends(b, i, 0, Some(true));
                }
                if !ended && self.runners.iter().all(|r| r.wire.is_some()) {
                    break;
                }
            }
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
