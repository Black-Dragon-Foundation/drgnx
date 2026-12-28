//! The pressure of a store: how hard its disk is to write to, as one typed state (design: Hrafn redesign ledger, "Disk
//! pressure design", 4.5).
//!
//! - **One owner, one writer.** The store thread owns a [`Gauge`] and is the only code that feeds it ([`Event`]s of its own
//!   work). Everyone else reads the [`Reading`] of the store's disk ([`crate::Handle::pressure`]), which the store's level
//!   feeds ([`crate::disk`]: the one state of every store on a disk), or waits for it to change
//!   ([`crate::Handle::pressure_watch`]). No copy of the state lives in a producer.
//! - **A large write is no slow disk.** A commit counts with its time less what its bytes take on a disk that is well
//!   ([`Limits::disk_rate`]), so a large step of the index says nothing about the disk by its size alone.
//! - **It ends at another limit than it begins.** The WAL raises a state at [`Limits::wal_warn`] and ends it below
//!   [`Limits::wal_clear`]; slow commits end after [`Limits::calm`] good ones. So a state does not come and go at one
//!   limit, and no time holds it.
//! - **Events move it, a clock never does.** A commit's time, the age of a background request the thread takes, the WAL's size
//!   after a write and the depth of the background lane are the only inputs. An idle store keeps its last reading and says
//!   how old it is ([`Reading::age`]); it does not decay, and nothing probes it.
//! - **A stale reading is no evidence.** A reading older than [`STALE`] says nothing of the disk now, so a producer that
//!   waits on it stops waiting and goes on with its next job, which measures again.
//! - **A restart starts [`Pressure::Normal`]** and measures again: the state is never stored.

use std::time::Duration;
use stund::Instant;

/// How old a reading may be before a waiting producer no longer counts it. It decides no result by a clock: it says that
/// a reading older than this is no evidence of the disk now (the store may be idle, its disk may be well again), so the
/// producer goes on with its next job, and that job's own commit measures the disk. The state still changes by events only.
pub const STALE: Duration = Duration::from_secs(60);

/// Test-hooks: a hub that has this variable set to `1` judges every store by [`Limits::never_moved`], so a loaded build
/// machine's disk never holds tier 2 of a test hub (the same cut as the power root and the machine tree).
#[cfg(feature = "test-hooks")]
pub const NEVER_MOVED_VAR: &str = "DRGNX_TEST_DISK_NEVER_MOVED";

/// Why a store is not [`Pressure::Normal`]: a typed reason, with the number that made it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PressureWhy {
    /// The commits take long (the smoothed commit time, milliseconds).
    CommitSlow { ms: u64 },
    /// A background request waited long for the thread (milliseconds).
    QueueAge { ms: u64 },
    /// The checkpoint is behind: the WAL holds this many bytes of frames that none has copied back.
    CheckpointBehind { wal_bytes: u64 },
    /// The background lane's room is taken: producers wait for it.
    BackgroundFull,
}

impl PressureWhy {
    /// The reason in words, with its number.
    pub fn text(&self) -> String {
        match self {
            PressureWhy::CommitSlow { ms } => format!("commits take {ms} ms"),
            PressureWhy::QueueAge { ms } => format!("a background request waited {ms} ms"),
            PressureWhy::CheckpointBehind { wal_bytes } => {
                format!("the WAL holds {} MiB", wal_bytes >> 20)
            }
            PressureWhy::BackgroundFull => "the background lane is full".to_owned(),
        }
    }
}

/// A store's pressure. Every state but `Normal` carries its reason and since when.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pressure {
    #[default]
    Normal,
    /// Background work waits; the interactive lane goes on.
    Elevated { since: Instant, why: PressureWhy },
    /// The disk cannot keep up: background work that can pause does.
    Saturated { since: Instant, why: PressureWhy },
}

impl Pressure {
    /// The name on the wire and in the status.
    pub fn name(&self) -> &'static str {
        match self {
            Pressure::Normal => "normal",
            Pressure::Elevated { .. } => "elevated",
            Pressure::Saturated { .. } => "saturated",
        }
    }

    /// The reason (none for `Normal`).
    pub fn why(&self) -> Option<PressureWhy> {
        match self {
            Pressure::Normal => None,
            Pressure::Elevated { why, .. } | Pressure::Saturated { why, .. } => Some(*why),
        }
    }

    /// The state of LEVEL (1 `elevated`, else `saturated`) for WHY, entered at SINCE.
    pub(crate) fn at(level: u8, why: PressureWhy, since: Instant) -> Pressure {
        match level {
            1 => Pressure::Elevated { since, why },
            _ => Pressure::Saturated { since, why },
        }
    }

    /// When the state was entered (none for `Normal`).
    pub(crate) fn since(&self) -> Option<Instant> {
        match self {
            Pressure::Normal => None,
            Pressure::Elevated { since, .. } | Pressure::Saturated { since, .. } => Some(*since),
        }
    }

    pub(crate) fn level(&self) -> u8 {
        match self {
            Pressure::Normal => 0,
            Pressure::Elevated { .. } => 1,
            Pressure::Saturated { .. } => 2,
        }
    }
}

/// What the store thread publishes: the pressure, and when the thread last measured (none: it never did since it started).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reading {
    pub pressure: Pressure,
    pub seen_at: Option<Instant>,
}

impl Reading {
    /// What a store says before its first measurement.
    pub const UNSEEN: Reading = Reading {
        pressure: Pressure::Normal,
        seen_at: None,
    };

    /// How long before NOW the thread measured (none: never). NOW is the caller's one reading of the clock for the whole
    /// decision: a reading judged stale by one call and fresh by the next, from two reads of the clock, was a fault.
    pub fn age(&self, now: Instant) -> Option<Duration> {
        self.seen_at.map(|t| now.saturating_duration_since(t))
    }

    /// Whether the reading is, at NOW, older than [`STALE`]: a producer does not wait on it.
    pub fn stale(&self, now: Instant) -> bool {
        self.age(now).is_some_and(|a| a >= STALE)
    }

    /// How long from NOW the reading stays evidence (zero: it is stale at NOW; none: it was never taken).
    pub fn fresh_for(&self, now: Instant) -> Option<Duration> {
        self.age(now).map(|a| STALE.saturating_sub(a))
    }

    /// The pressure producers act on at NOW: the pressure while the reading is fresh, `Normal` once it is stale.
    pub fn effective(&self, now: Instant) -> Pressure {
        if self.stale(now) {
            Pressure::Normal
        } else {
            self.pressure
        }
    }

    /// The state in words for the status at NOW: `elevated (commits take 340 ms), last seen 40 s ago`.
    pub fn text(&self, now: Instant) -> String {
        let seen = match self.age(now) {
            Some(a) => format!(", last seen {} s ago", a.as_secs()),
            None => ", not measured yet".to_owned(),
        };
        match self.pressure.why() {
            Some(why) => format!("{} ({}){seen}", self.pressure.name(), why.text()),
            None => format!("normal{seen}"),
        }
    }
}

/// The numbers that judge a store's own events. [`Limits::DEFAULT`] are first values; the `perf/` rows and the property
/// test pin them.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// The smoothed commit time from which the store is `Elevated`.
    pub commit_slow: Duration,
    /// The smoothed commit time from which it is `Saturated`.
    pub commit_stall: Duration,
    /// The bytes that a disk which is well writes in a second: a commit counts with its time less that of its bytes.
    pub disk_rate: u64,
    /// The age of a background request, when the thread takes it, from which the store is `Elevated`.
    pub queue_slow: Duration,
    /// The WAL size from which the store is `Elevated`.
    pub wal_warn: u64,
    /// The WAL size under which a state that the WAL raised ends: well under `wal_warn`, so the writes that go on then do
    /// not raise it again at once.
    pub wal_clear: u64,
    /// The WAL size from which it is `Saturated`, and the size of the whole log, copied back or not, from which it is cut
    /// ([`crate::sync`]).
    pub wal_hard: u64,
    /// The background requests waiting from which the store is `Saturated`.
    pub depth_full: usize,
    /// How many commits under the lower bound end a state (hysteresis: the state does not flap).
    pub calm: u32,
}

impl Limits {
    pub const DEFAULT: Limits = Limits {
        commit_slow: Duration::from_millis(100),
        commit_stall: Duration::from_secs(1),
        disk_rate: 32 << 20,
        queue_slow: Duration::from_secs(1),
        wal_warn: 16 << 20,
        wal_clear: 8 << 20,
        wal_hard: 64 << 20,
        depth_full: crate::thread::BACKGROUND,
        calm: 8,
    };

    /// The limits a store opened by the hub judges by: [`Limits::DEFAULT`]; with `test-hooks`, the variable
    /// [`NEVER_MOVED_VAR`] set to `1` says [`Limits::never_moved`] ([`Limits::judged_by`]).
    pub fn standard() -> Limits {
        #[cfg(feature = "test-hooks")]
        return Limits::judged_by(stig::var(NEVER_MOVED_VAR).as_deref());
        #[cfg(not(feature = "test-hooks"))]
        Limits::DEFAULT
    }

    /// [`Limits::standard`] for the value SETTING of [`NEVER_MOVED_VAR`] (none: not set).
    #[cfg(feature = "test-hooks")]
    pub fn judged_by(setting: Option<&str>) -> Limits {
        if setting == Some("1") {
            Limits::never_moved()
        } else {
            Limits::DEFAULT
        }
    }

    /// Limits that no disk, however slow, reaches (a test's: the pressure stays `normal` whatever the machine's load). No
    /// time reaches them either: a test that moves its clock by an hour while a request waits makes that request an hour old.
    #[cfg(feature = "test-hooks")]
    pub const fn never_moved() -> Limits {
        Limits {
            commit_slow: Duration::MAX,
            commit_stall: Duration::MAX,
            queue_slow: Duration::MAX,
            wal_warn: u64::MAX,
            wal_hard: u64::MAX,
            depth_full: usize::MAX,
            ..Limits::DEFAULT
        }
    }
}

/// One measurement of the store thread's own work.
#[derive(Clone, Copy, Debug)]
pub enum Event {
    /// A commit took this long, and wrote this many bytes to the log.
    Commit { took: Duration, bytes: u64 },
    /// A background request, when the thread took it, had waited this long.
    QueueAge(Duration),
    /// The bytes of the frames that the WAL holds and no checkpoint has copied back, after a write (not the file's size:
    /// a checkpoint leaves the file as large as it was).
    Wal(u64),
    /// The same after a checkpoint's report: the one reading that also ends a state the WAL raised (a write's reading
    /// before the checkpoint ran says only that frames still wait).
    Checkpointed(u64),
    /// The background requests that wait, when the thread took one.
    Depth(usize),
    /// A test's: the gauge judges by these limits from now on (a test that waits for a store's work must not meet the
    /// disk's speed: [`Limits::never_moved`]).
    #[cfg(feature = "test-hooks")]
    JudgeBy(Limits),
}

/// The judge: the thread's own state, fed by [`Event`]s and nothing else. Pure: the instants are the caller's.
#[derive(Debug)]
pub struct Gauge {
    limits: Limits,
    state: Pressure,
    seen_at: Option<Instant>,
    /// The smoothed commit time (seconds), weighted 1/4 to the newest.
    mean: Option<f64>,
    /// Commits in a row under the current state's level.
    calm: u32,
    /// The highest level (and why) those commits showed: what the state steps down to.
    easing: Option<(u8, PressureWhy)>,
}

impl Gauge {
    pub fn new(limits: Limits) -> Gauge {
        Gauge {
            limits,
            state: Pressure::Normal,
            seen_at: None,
            mean: None,
            calm: 0,
            easing: None,
        }
    }

    /// The limits that it judges by.
    pub(crate) fn limits(&self) -> &Limits {
        &self.limits
    }

    /// What the gauge says now.
    pub fn reading(&self) -> Reading {
        Reading {
            pressure: self.state,
            seen_at: self.seen_at,
        }
    }

    /// What this store says to its disk: its level (1 `elevated`, 2 `saturated`) and why, or none for `normal`.
    pub fn own(&self) -> Option<(u8, PressureWhy)> {
        self.state.why().map(|why| (self.state.level(), why))
    }

    /// The state falls to TARGET (none: `normal`) at NOW.
    fn fall(&mut self, now: Instant, target: Option<(u8, PressureWhy)>) {
        self.state = match target {
            Some((level, why)) => Pressure::at(level, why, now),
            None => Pressure::Normal,
        };
        self.calm = 0;
        self.easing = None;
    }

    /// What EVENT says of the disk: the level it reaches (1 `elevated`, 2 `saturated`) and why, or none. A commit first
    /// moves the smoothed commit time.
    fn judge(&mut self, event: Event) -> Option<(u8, PressureWhy)> {
        let l = self.limits;
        match event {
            Event::Commit { took, bytes } => {
                let written =
                    Duration::from_micros(bytes.saturating_mul(1_000_000) / l.disk_rate.max(1));
                let s = took.saturating_sub(written).as_secs_f64();
                let mean = self.mean.map_or(s, |m| m + (s - m) / 4.0);
                self.mean = Some(mean);
                let mean = Duration::from_secs_f64(mean);
                let why = PressureWhy::CommitSlow {
                    ms: u64::try_from(mean.as_millis()).unwrap_or(u64::MAX),
                };
                if mean >= l.commit_stall {
                    Some((2, why))
                } else if mean >= l.commit_slow {
                    Some((1, why))
                } else {
                    None
                }
            }
            Event::QueueAge(waited) => (waited >= l.queue_slow).then(|| {
                let ms = u64::try_from(waited.as_millis()).unwrap_or(u64::MAX);
                (1, PressureWhy::QueueAge { ms })
            }),
            Event::Wal(bytes) | Event::Checkpointed(bytes) => {
                let why = PressureWhy::CheckpointBehind { wal_bytes: bytes };
                let behind = matches!(self.state.why(), Some(PressureWhy::CheckpointBehind { .. }));
                // a state that the WAL raised lasts down to the lower limit
                let warn = if behind { l.wal_clear } else { l.wal_warn };
                if bytes >= l.wal_hard {
                    Some((2, why))
                } else if bytes >= warn {
                    Some((1, why))
                } else {
                    None
                }
            }
            Event::Depth(n) => (n >= l.depth_full).then_some((2, PressureWhy::BackgroundFull)),
            #[cfg(feature = "test-hooks")]
            Event::JudgeBy(_) => None,
        }
    }

    /// Takes EVENT, measured at NOW. Whether the pressure (not only its reading's time) changed.
    ///
    /// - An event that reaches a higher level than the state's raises it at once; one at the state's own level keeps it
    ///   as it is (its reason stays the one it was entered with, so a change is one change).
    /// - The way down is by commits only: `calm` commits in a row under the state's level step it down, to the highest
    ///   level those commits showed (`normal` when none showed one). A commit at the state's level starts the count again.
    ///   A state that the WAL raised (`CheckpointBehind`) also falls with the WAL: a `Wal` reading below its level (the
    ///   checkpoint's report) sets the state to the level that reading reaches, or `normal`.
    pub fn observe(&mut self, now: Instant, event: Event) -> bool {
        // a test's: the gauge starts over under the new limits (no state, no smoothed time, no count)
        #[cfg(feature = "test-hooks")]
        if let Event::JudgeBy(limits) = event {
            let before = self.state;
            *self = Gauge::new(limits);
            self.seen_at = Some(now);
            return before != self.state;
        }
        let before = self.state;
        self.seen_at = Some(now);
        let reached = self.judge(event);
        let current = self.state.level();
        match reached {
            Some((level, why)) if level > current => {
                self.state = Pressure::at(level, why, now);
                self.calm = 0;
                self.easing = None;
            }
            Some((level, _)) if level == current => {
                self.calm = 0;
                self.easing = None;
            }
            // the checkpoint's report is an event of the cause that raised this state: the frames that wait fell, so the
            // state falls with them (no commit may follow it on an idle store, and the commits that ran while the
            // checkpoint was behind each read the frames that still pended)
            lower
                if matches!(event, Event::Checkpointed(_))
                    && matches!(self.state.why(), Some(PressureWhy::CheckpointBehind { .. })) =>
            {
                self.fall(now, lower);
            }
            lower => {
                if matches!(event, Event::Commit { .. }) && current > 0 {
                    self.calm += 1;
                    if let Some((level, why)) = lower
                        && self.easing.is_none_or(|(e, _)| level > e)
                    {
                        self.easing = Some((level, why));
                    }
                    if self.calm >= self.limits.calm {
                        self.fall(now, self.easing);
                    }
                }
            }
        }
        before != self.state
    }
}

/// What a producer holds to wait on a store's pressure ([`crate::Handle::pressure_watch`]).
pub type Watch = tokio::sync::watch::Receiver<Reading>;

/// Resolves when any of the stores' readings moves (a producer that waits on several stores at once). It never resolves
/// for a store whose thread has ended, and with no store at all: the waiter has its own bound ([`Reading::fresh_for`]).
pub async fn changed_any(rx: &mut [Watch]) {
    use std::future::Future;
    use std::pin::Pin;
    use std::task::Poll;
    let mut waits: Vec<Pin<Box<dyn Future<Output = ()> + Send + '_>>> = Vec::new();
    for r in rx.iter_mut() {
        waits.push(Box::pin(async move {
            // a store whose thread ended has nothing more to say
            if r.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }));
    }
    std::future::poll_fn(|cx| {
        for w in &mut waits {
            if w.as_mut().poll(cx).is_ready() {
                return Poll::Ready(());
            }
        }
        Poll::Pending
    })
    .await;
}

/// What holds a producer now, given the readings of the disks it writes to: a fresh `Saturated` reading holds it always
/// (`overriding`, the user's `index now`, too: the disk cannot take more), a fresh `Elevated` one unless OVERRIDING. A
/// stale reading holds nothing ([`Reading::effective`]). The reason is the worst reading's.
pub fn holds(readings: &[Reading], overriding: bool, now: Instant) -> Option<PressureWhy> {
    let mut elevated = None;
    for r in readings {
        match r.effective(now) {
            Pressure::Saturated { why, .. } => return Some(why),
            Pressure::Elevated { why, .. } if !overriding => {
                elevated.get_or_insert(why);
            }
            Pressure::Elevated { .. } | Pressure::Normal => {}
        }
    }
    elevated
}

/// How long until the readings that hold go stale (the wait's own bound: a disk that is idle changes nothing, so the hold
/// ends when its reading is no evidence any more). None: no reading holds.
pub fn recheck_in(readings: &[Reading], overriding: bool, now: Instant) -> Option<Duration> {
    readings
        .iter()
        .filter(|r| match r.effective(now) {
            Pressure::Saturated { .. } => true,
            Pressure::Elevated { .. } => !overriding,
            Pressure::Normal => false,
        })
        .filter_map(|r| r.fresh_for(now))
        .min()
}

/// Returns once the disk of WATCH does not say it is saturated (a stale reading is no evidence): the one wait of every
/// producer of background work (merges, backfill, import, telemetry). The wait ends on the disk's next reading (an event:
/// a report, a leave, or the fall at the hold's end), and by the clock only where the reading goes stale. A closed watch
/// (the last store of the disk has ended) returns at once: nothing is left to be slow, and a second call returns at once
/// too.
pub async fn calm(watch: &mut Watch) {
    loop {
        let reading = *watch.borrow_and_update();
        let now = Instant::now();
        if holds(&[reading], true, now).is_none() {
            return;
        }
        let stale = recheck_in(&[reading], true, now);
        tokio::select! {
            changed = watch.changed() => {
                if changed.is_err() {
                    return;
                }
            }
            () = async {
                match stale {
                    // timer: peer-may-vanish — the reading goes stale when no store says more
                    Some(d) => stund::sleep(d).await,
                    None => std::future::pending().await,
                }
            } => {}
        }
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (no store, no clock, no process): the gauge fed by events at instants a test chooses.
    use super::*;

    /// A test hub that says `1` takes the disk's speed out of its stores' pressure (a build machine's load held tier 2 of
    /// the query tests for minutes, 2026-12-17); any other value, and no value, is the standard limits.
    #[cfg(feature = "test-hooks")]
    #[test]
    fn the_test_hook_names_limits_that_no_disk_reaches() {
        let never = Limits::judged_by(Some("1"));
        assert!(never.commit_slow >= Duration::from_secs(3600), "{never:?}");
        assert!(never.commit_stall >= Duration::from_secs(3600), "{never:?}");
        assert_eq!(never.wal_hard, u64::MAX);
        for other in [None, Some(""), Some("0")] {
            let l = Limits::judged_by(other);
            assert_eq!(l.commit_slow, Limits::DEFAULT.commit_slow, "{other:?}");
        }
    }

    /// A test moves its clock by hours while a request waits or a commit runs: the limits that nothing reaches hold then
    /// too (`muninn`'s refused text waited for a store that called itself slow, 2026-12-27).
    #[cfg(feature = "test-hooks")]
    #[test]
    fn no_jump_of_the_clock_reaches_the_limits_that_no_disk_reaches() {
        let mut g = Gauge::new(Limits::never_moved());
        let week = Duration::from_secs(7 * 24 * 3600);
        g.observe(at(1), Event::QueueAge(week));
        g.observe(at(2), commit(week));
        assert_eq!(g.reading().pressure, Pressure::Normal);
    }

    /// `changed_any` waits for the first of several readings to move; a receiver that has none to wait for never ends it.
    #[test]
    fn changed_any_ends_with_the_first_change_and_not_without_one() {
        use std::future::Future;
        use std::task::{Context, Poll, Waker};
        let (a, ra) = tokio::sync::watch::channel(Reading::UNSEEN);
        let (b, rb) = tokio::sync::watch::channel(Reading::UNSEEN);
        let (gone, rgone) = tokio::sync::watch::channel(Reading::UNSEEN);
        drop(gone);
        let mut all = [ra, rb, rgone];
        let mut cx = Context::from_waker(Waker::noop());
        {
            let mut wait = std::pin::pin!(changed_any(&mut all));
            assert_eq!(wait.as_mut().poll(&mut cx), Poll::Pending, "nothing moved");
            assert_eq!(
                wait.as_mut().poll(&mut cx),
                Poll::Pending,
                "an ended store is no change"
            );
            let moved = Reading {
                pressure: Pressure::Normal,
                seen_at: Some(at(1)),
            };
            b.send(moved).unwrap();
            assert_eq!(
                wait.as_mut().poll(&mut cx),
                Poll::Ready(()),
                "the second moved"
            );
        }
        let mut wait = std::pin::pin!(changed_any(&mut []));
        assert_eq!(
            wait.as_mut().poll(&mut cx),
            Poll::Pending,
            "no store: no end"
        );
        drop(a);
    }

    fn at(s: u64) -> Instant {
        Instant::ORIGIN + Duration::from_secs(s)
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// A commit so small that its bytes take no time.
    fn commit(took: Duration) -> Event {
        Event::Commit { took, bytes: 0 }
    }

    /// The size of a write is no slow disk: a step of the index that writes 24 MiB in 700 ms leaves the state normal, and
    /// the same time for a small commit raises it. A disk that is slow for its bytes too is still seen.
    #[test]
    fn a_large_commit_counts_with_its_time_less_that_of_its_bytes() {
        let large = |took| Event::Commit {
            took,
            bytes: 24 << 20,
        };
        let mut g = Gauge::new(Limits::DEFAULT);
        for i in 0..32 {
            g.observe(at(i), large(ms(700)));
        }
        assert_eq!(g.reading().pressure, Pressure::Normal);
        let mut g = Gauge::new(Limits::DEFAULT);
        g.observe(at(1), commit(ms(700)));
        assert!(matches!(g.reading().pressure, Pressure::Elevated { .. }));
        let mut g = Gauge::new(Limits::DEFAULT);
        g.observe(at(1), large(ms(3000)));
        assert!(
            matches!(
                g.reading().pressure,
                Pressure::Saturated {
                    why: PressureWhy::CommitSlow { ms: 2250 },
                    ..
                }
            ),
            "{:?}",
            g.reading()
        );
    }

    /// The WAL raises the state at one limit and ends it at a lower one: a log that goes up and down between the two
    /// neither raises a state nor ends one, however many good commits come with it.
    #[test]
    fn a_wal_between_its_two_limits_changes_nothing() {
        let l = Limits::DEFAULT;
        let between = l.wal_warn - 1;
        let mut g = Gauge::new(l);
        g.observe(at(1), Event::Wal(between));
        g.observe(at(1), Event::Checkpointed(between));
        assert_eq!(g.reading().pressure, Pressure::Normal, "it raises none");
        g.observe(at(2), Event::Wal(l.wal_warn));
        assert!(matches!(g.reading().pressure, Pressure::Elevated { .. }));
        for i in 0..u64::from(4 * l.calm) {
            g.observe(at(3 + i), commit(ms(1)));
            g.observe(at(3 + i), Event::Wal(between));
            g.observe(at(3 + i), Event::Checkpointed(l.wal_clear));
            assert!(
                matches!(g.reading().pressure, Pressure::Elevated { .. }),
                "it ends none"
            );
        }
        assert!(g.observe(at(90), Event::Checkpointed(l.wal_clear - 1)));
        assert_eq!(g.reading().pressure, Pressure::Normal);
    }

    /// Slow commits raise the state at once, with the reason; fast ones end it only after `calm` of them (hysteresis).
    #[test]
    fn slow_commits_raise_it_and_calm_ones_end_it() {
        let mut g = Gauge::new(Limits::DEFAULT);
        assert_eq!(g.reading(), Reading::UNSEEN);
        for i in 0..3 {
            g.observe(at(i), commit(ms(400)));
        }
        let Pressure::Elevated { why, .. } = g.reading().pressure else {
            panic!("slow commits: {:?}", g.reading());
        };
        assert!(
            matches!(why, PressureWhy::CommitSlow { ms } if ms >= 100),
            "{why:?}"
        );
        // fast commits: the smoothed time falls, then `calm` commits in a row end the state
        let mut ended = None;
        for i in 0..64u64 {
            g.observe(at(10 + i), commit(ms(2)));
            if g.reading().pressure == Pressure::Normal {
                ended = Some(i);
                break;
            }
        }
        let ended = ended.expect("fast commits end the state");
        assert!(
            ended >= u64::from(Limits::DEFAULT.calm),
            "ended after {ended} commits"
        );
    }

    /// A smoothed commit time past the stall bound is `Saturated`; the state steps down one level at a time.
    #[test]
    fn a_stalled_disk_is_saturated_and_steps_down_through_elevated() {
        let mut g = Gauge::new(Limits::DEFAULT);
        for i in 0..4 {
            g.observe(at(i), commit(Duration::from_secs(3)));
        }
        assert!(
            matches!(g.reading().pressure, Pressure::Saturated { .. }),
            "{:?}",
            g.reading()
        );
        let mut saw_elevated = false;
        for i in 0..200u64 {
            g.observe(at(10 + i), commit(ms(1)));
            saw_elevated |= matches!(g.reading().pressure, Pressure::Elevated { .. });
            if g.reading().pressure == Pressure::Normal {
                break;
            }
        }
        assert_eq!(g.reading().pressure, Pressure::Normal);
        assert!(saw_elevated, "it went down by steps");
    }

    /// The other inputs: a background request that waited long, a large WAL, a full background lane.
    #[test]
    fn queue_age_the_wal_and_the_lane_raise_it_with_their_own_reasons() {
        let mut g = Gauge::new(Limits::DEFAULT);
        g.observe(at(1), Event::QueueAge(Duration::from_secs(2)));
        assert!(
            matches!(
                g.reading().pressure.why(),
                Some(PressureWhy::QueueAge { ms: 2000 })
            ),
            "{:?}",
            g.reading()
        );
        let mut g = Gauge::new(Limits::DEFAULT);
        g.observe(at(1), Event::Wal(80 << 20));
        assert!(
            matches!(
                g.reading().pressure,
                Pressure::Saturated {
                    why: PressureWhy::CheckpointBehind { .. },
                    ..
                }
            ),
            "{:?}",
            g.reading()
        );
        let mut g = Gauge::new(Limits::DEFAULT);
        g.observe(at(1), Event::Depth(Limits::DEFAULT.depth_full));
        assert!(
            matches!(
                g.reading().pressure,
                Pressure::Saturated {
                    why: PressureWhy::BackgroundFull,
                    ..
                }
            ),
            "{:?}",
            g.reading()
        );
    }

    /// The WAL reading that raised a state also ends it: the checkpoint's report (a `Wal` event of the frames still
    /// pending) arrives after the commits that ran while it was behind, and no commit follows it on an idle store.
    #[test]
    fn a_wal_reading_that_falls_ends_the_state_it_raised() {
        let mut g = Gauge::new(Limits::DEFAULT);
        g.observe(at(1), Event::Wal(80 << 20));
        // the commits of the wait read the frames that still pend: the state stays
        for i in 0..24u64 {
            g.observe(at(2 + i), commit(ms(1)));
            g.observe(at(2 + i), Event::Wal(80 << 20));
        }
        assert!(matches!(g.reading().pressure, Pressure::Saturated { .. }));
        // the checkpoint's report: nothing pends, and no commit follows
        assert!(g.observe(at(100), Event::Checkpointed(0)));
        assert_eq!(g.reading().pressure, Pressure::Normal);
        // a write's reading of no pending frames does not end it: no checkpoint has run
        g.observe(at(101), Event::Wal(80 << 20));
        g.observe(at(102), Event::Wal(0));
        assert!(matches!(g.reading().pressure, Pressure::Saturated { .. }));
        // a lower reading that is still a warning leaves the lower level, with its own number
        g.observe(at(120), Event::Checkpointed(20 << 20));
        assert!(
            matches!(
                g.reading().pressure,
                Pressure::Elevated {
                    why: PressureWhy::CheckpointBehind { wal_bytes },
                    ..
                } if wal_bytes == 20 << 20
            ),
            "{:?}",
            g.reading()
        );
        // a state that another cause raised is not the WAL's to end
        let mut g = Gauge::new(Limits::DEFAULT);
        g.observe(at(1), Event::QueueAge(Duration::from_secs(5)));
        g.observe(at(2), Event::Checkpointed(0));
        assert!(matches!(
            g.reading().pressure,
            Pressure::Elevated {
                why: PressureWhy::QueueAge { .. },
                ..
            }
        ));
    }

    fn any_event() -> impl proptest::strategy::Strategy<Value = Event> {
        use proptest::prelude::*;
        prop_oneof![
            (0u64..4000, 0u64..(32 << 20)).prop_map(|(n, bytes)| Event::Commit {
                took: Duration::from_millis(n),
                bytes,
            }),
            (0u64..4000).prop_map(|n| Event::QueueAge(Duration::from_millis(n))),
            (0u64..(128 << 20)).prop_map(Event::Wal),
            (0u64..(128 << 20)).prop_map(Event::Checkpointed),
            (0usize..64).prop_map(Event::Depth),
        ]
    }

    proptest::proptest! {
        /// Over random event sequences: every state but `Normal` has a reason; `observe` says a change exactly when the
        /// pressure moved; the reading's time is the last event's; from any state, enough fast commits end it (every state
        /// reaches an end by events); and a restart (a new gauge fed the same events) reads the same, and starts `Normal`.
        #[test]
        fn the_state_always_has_a_reason_an_exit_and_a_clean_restart(
            events in proptest::collection::vec(any_event(), 0..64),
        ) {
            let run = |events: &[Event]| -> Result<Gauge, proptest::test_runner::TestCaseError> {
                let mut g = Gauge::new(Limits::DEFAULT);
                for (i, e) in events.iter().enumerate() {
                    let before = g.reading().pressure;
                    let changed = g.observe(at(i as u64), *e);
                    let r = g.reading();
                    proptest::prop_assert_eq!(changed, before != r.pressure);
                    proptest::prop_assert_eq!(r.seen_at, Some(at(i as u64)));
                    proptest::prop_assert_eq!(r.pressure == Pressure::Normal, r.pressure.why().is_none());
                }
                Ok(g)
            };
            let mut g = run(&events)?;
            // the restart: a new gauge starts normal and unseen, and the same events give the same reading
            proptest::prop_assert_eq!(Gauge::new(Limits::DEFAULT).reading(), Reading::UNSEEN);
            proptest::prop_assert_eq!(run(&events)?.reading(), g.reading());
            // the entry: a run of stalled commits puts any state at `saturated`, whatever came before
            for i in 0..8u64 {
                g.observe(at(500 + i), commit(Duration::from_secs(5)));
            }
            proptest::prop_assert!(
                matches!(g.reading().pressure, Pressure::Saturated { .. }),
                "{:?}",
                g.reading()
            );
            // the exit: fast commits alone end any state
            for i in 0..200u64 {
                g.observe(at(1000 + i), commit(ms(1)));
            }
            proptest::prop_assert_eq!(g.reading().pressure, Pressure::Normal);
            // the exit of a real producer: each write sends its commit and then the frames that wait for a checkpoint
            // (none), and that pair ends any state too
            for i in 0..8u64 {
                g.observe(at(2000 + i), commit(Duration::from_secs(5)));
            }
            proptest::prop_assert!(
                matches!(g.reading().pressure, Pressure::Saturated { .. }),
                "{:?}",
                g.reading()
            );
            for i in 0..200u64 {
                g.observe(at(3000 + 2 * i), commit(ms(1)));
                g.observe(at(3001 + 2 * i), Event::Wal(0));
            }
            proptest::prop_assert_eq!(g.reading().pressure, Pressure::Normal);
        }
    }

    /// An idle store keeps its reading: no time passing changes the state, and the reading says how old it is; past
    /// `STALE` a producer no longer counts it.
    #[test]
    fn an_idle_store_keeps_its_reading_and_a_stale_one_is_no_evidence() {
        let mut g = Gauge::new(Limits::DEFAULT);
        g.observe(Instant::ORIGIN, Event::QueueAge(Duration::from_secs(5)));
        let before = g.reading();
        assert!(matches!(before.pressure, Pressure::Elevated { .. }));
        let fresh = Instant::ORIGIN + (STALE - Duration::from_secs(1));
        assert_eq!(g.reading(), before, "no clock writes the state");
        assert!(!g.reading().stale(fresh));
        assert!(g.reading().effective(fresh) != Pressure::Normal);
        let old = fresh + Duration::from_secs(2);
        assert_eq!(g.reading(), before, "the state is still the last one");
        assert!(g.reading().stale(old));
        assert_eq!(
            g.reading().effective(old),
            Pressure::Normal,
            "a stale reading holds no producer"
        );
        let text = g.reading().text(old);
        assert!(text.contains("last seen 61 s ago"), "{text}");
    }

    /// One instant is one decision: at the edge of [`STALE`] the reading is stale and has no time left, at the same NOW,
    /// whichever method asks (before, `stale` and `fresh_for` each read the clock, and one could say fresh while the
    /// other said zero left).
    #[test]
    fn at_the_edge_of_stale_every_question_gives_one_answer() {
        let at = Instant::ORIGIN;
        let r = Reading {
            pressure: Pressure::Elevated {
                since: at,
                why: PressureWhy::CommitSlow { ms: 400 },
            },
            seen_at: Some(at),
        };
        let just_under = at + STALE - Duration::from_millis(1);
        assert!(!r.stale(just_under));
        assert_eq!(r.fresh_for(just_under), Some(Duration::from_millis(1)));
        assert!(r.effective(just_under) != Pressure::Normal);
        // at the edge: stale, nothing left, and no pressure: all at once
        let edge = at + STALE;
        assert!(r.stale(edge));
        assert_eq!(r.fresh_for(edge), Some(Duration::ZERO));
        assert_eq!(r.effective(edge), Pressure::Normal);
        // never measured: no age, no time left, not stale
        assert_eq!(Reading::UNSEEN.age(edge), None);
        assert_eq!(Reading::UNSEEN.fresh_for(edge), None);
        assert!(!Reading::UNSEEN.stale(edge));
    }
}
