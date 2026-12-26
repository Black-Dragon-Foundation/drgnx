use super::hangs::{self, Hangs};
use super::notify::Notifier;
use super::watch::{Act, Watch};
use super::{Published, Stop};
use kvedja::control::client;
use saman::beat::{BeatNow, Health, State};
use std::os::unix::net::UnixDatagram;
use std::sync::Arc;
use std::time::Duration;
use stofn::exit::Exit;
use stund::real::Instant;

const BUDGET: Duration = Duration::from_millis(250);
const LOOK: Duration = Duration::from_millis(100);

/// A beat as read: PROCESS true is a `Process` beat, false a `Shown` one.
fn beat(name: &'static str, state: State, progress: u64, process: bool) -> BeatNow {
    beat_of(
        name,
        state,
        progress,
        if process {
            Health::Process
        } else {
            Health::Shown
        },
    )
}

fn beat_of(name: &'static str, state: State, progress: u64, health: Health) -> BeatNow {
    BeatNow {
        name,
        state,
        label: "work",
        progress,
        age: Duration::ZERO,
        budget: BUDGET,
        health,
    }
}

/// The looks of WATCH at T0 + k * LOOK for k in 0..N, each given `beats(k)`: every act, with the look it came at.
fn looks(
    watch: &mut Watch,
    t0: Instant,
    n: u32,
    beats: impl Fn(u32) -> Vec<BeatNow>,
) -> Vec<(u32, Act)> {
    (0..n)
        .flat_map(|k| {
            watch
                .look(t0 + LOOK * k, &beats(k))
                .into_iter()
                .map(move |a| (k, a))
        })
        .collect()
}

fn count(acts: &[(u32, Act)], f: impl Fn(&Act) -> bool) -> usize {
    acts.iter().filter(|(_, a)| f(a)).count()
}

// the forced end ends the hub's children and leaves a job's process alone: the next hub's job store adopts it
#[test]
fn the_forced_end_leaves_a_jobs_group_alone() {
    saman::entry(|b| {
        use draugr::groups::{Owner, forget, register};
        // SAFETY: getppid(2) has no memory effects.
        let parent = unsafe { libc::getppid() };
        let me = i32::try_from(std::process::id()).expect("a pid");
        register(b, me, Owner::Hub);
        register(b, parent, Owner::JobStore);
        let ends: Vec<i32> = super::forced::groups_to_end(b)
            .iter()
            .filter_map(|r| r.pid)
            .collect();
        forget(me);
        forget(parent);
        assert!(ends.contains(&me), "{ends:?}");
        assert!(!ends.contains(&parent), "{ends:?}");
    })
    .unwrap();
}

/// A drain NAME over a thread that ends once it is asked, or (STUCK) only once its sender is dropped. Gives what it ended
/// with to the test: the thread's owner, the sender, and whether it was asked.
fn drain_of(
    name: &'static str,
    stuck: bool,
) -> (
    super::Drain,
    saman::owner::ThreadEnd,
    std::sync::mpsc::Sender<()>,
    Arc<std::sync::atomic::AtomicBool>,
) {
    let asked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let (mark, ask) = (asked.clone(), tx.clone());
    let thread = saman::owner::ThreadEnd::start(
        name,
        move || {
            mark.store(true, std::sync::atomic::Ordering::SeqCst);
            if !stuck {
                saman::delivered(ask.send(()), "test: the ask");
            }
        },
        move |b| {
            saman::delivered(saman::recv(b, &rx), "test: the end");
        },
    )
    .unwrap();
    let stopper = thread.stopper();
    (super::Drain { name, stopper }, thread, tx, asked)
}

// the forced end waits on the threads' own end signals: it returns when the last one has ended, long before its limit
#[test]
fn the_drain_returns_when_the_threads_have_ended() {
    saman::entry(|b| {
        let (one, mut t1, _tx1, _) = drain_of("one", false);
        let (two, mut t2, _tx2, _) = drain_of("two", false);
        let begun = stund::real::instant();
        let open = super::forced::drain(b, &[one, two], Duration::from_secs(600));
        assert_eq!(open, Vec::<&str>::new());
        assert!(begun.elapsed() < Duration::from_secs(300));
        t1.wait_blocking();
        t2.wait_blocking();
    })
    .unwrap();
}

// a thread that never ends uses the limit and no more: the drain names it alone, and the thread after it was asked and
// has ended
#[test]
fn a_stuck_thread_ends_the_drain_at_its_limit_and_the_others_are_drained() {
    saman::entry(|b| {
        let (stuck, mut t1, tx1, asked1) = drain_of("stuck", true);
        let (good, mut t2, _tx2, asked2) = drain_of("good", false);
        // the forced end's own limit, in real time
        let within = super::forced::DRAIN_WITHIN;
        let begun = stund::real::instant();
        let open = super::forced::drain(b, &[stuck, good], within);
        let took = begun.elapsed();
        assert_eq!(open, vec!["stuck"]);
        assert!(took >= within, "it waits for the whole limit: {took:?}");
        assert!(took < Duration::from_secs(60), "and ends at it: {took:?}");
        for asked in [asked1, asked2] {
            assert!(asked.load(std::sync::atomic::Ordering::SeqCst));
        }
        tx1.send(()).unwrap();
        t1.wait_blocking();
        t2.wait_blocking();
    })
    .unwrap();
}

// an end before the wait begins is not missed: with no time left at all, the drain still sees it
#[test]
fn a_thread_that_ended_before_the_drain_is_not_waited_for() {
    saman::entry(|b| {
        let (gone, mut thread, tx, _) = drain_of("gone", true);
        tx.send(()).unwrap();
        thread.wait_blocking();
        let open = super::forced::drain(b, &[gone], Duration::ZERO);
        assert_eq!(open, Vec::<&str>::new());
    })
    .unwrap();
}

// a critical beat that is busy and does not move for three budgets: one dump, one warning, one notice, whatever the
// number of looks that find it
#[test]
fn a_stopped_beat_makes_one_dump_and_one_notice() {
    let mut w = Watch::new(Duration::from_secs(30), false);
    let acts = looks(&mut w, stund::real::instant(), 30, |_| {
        vec![beat("accept", State::Busy, 5, true)]
    });
    assert_eq!(count(&acts, |a| *a == Act::Dump), 1, "{acts:?}");
    assert_eq!(count(&acts, |a| matches!(a, Act::Warn(_))), 1, "{acts:?}");
    assert_eq!(count(&acts, |a| matches!(a, Act::Notice(_))), 1, "{acts:?}");
    let notice = acts
        .iter()
        .find_map(|(_, a)| match a {
            Act::Notice(n) => Some(n.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(notice["key"], "hub-stall");
    assert_eq!(notice["life"], "condition");
}

// a canary that the hub's own work holds late (a task dump pauses the workers) is no stall: no dump, no held ping, no
// hang count, however many looks find it. The same canary with no hold, or past the hold's bound, is the stall as before.
#[test]
fn a_canary_held_late_by_the_hubs_own_work_makes_no_dump_and_no_hang() {
    let canary = saman::beat::Beat::new("canary-own", &["tick"], BUDGET, Health::Process);
    canary.set_runtime_bound(true);
    canary.busy(0);
    // late as a paused runtime makes it: the beat's age is read as a second
    let late = || BeatNow {
        age: Duration::from_secs(1),
        ..canary.now()
    };
    let hold = saman::stall::own("test:dump", Duration::from_secs(60));
    let mut w = Watch::new(Duration::from_secs(30), false);
    let acts = looks(&mut w, stund::real::instant(), 10, |_| vec![late()]);
    let bad = |a: &Act| {
        matches!(
            a,
            Act::Dump | Act::HoldPing | Act::CountHang | Act::Notice(_)
        )
    };
    assert_eq!(count(&acts, bad), 0, "{acts:?}");
    assert!(!w.stalled());
    // the hold ends and the canary ticks once after it (until then it is still late from the hold): late as before
    // after that tick, it is now the stall
    drop(hold);
    canary.tick();
    let acts = looks(&mut w, stund::real::instant(), 10, |_| vec![late()]);
    assert_eq!(count(&acts, |a| *a == Act::Dump), 1, "{acts:?}");
    assert_eq!(count(&acts, |a| *a == Act::CountHang), 1, "{acts:?}");
}

// pings go every period while every critical beat lives, stop at once when one stands still or is dead, and a beat that
// is not critical changes nothing
#[test]
fn watchdog_ping_stops_when_a_critical_beat_stops() {
    let ping = |a: &Act| *a == Act::Ping;
    let every = Duration::from_secs(1);
    let t0 = stund::real::instant();

    let mut w = Watch::new(every, false);
    let live = looks(&mut w, t0, 35, |k| {
        vec![beat("accept", State::Busy, u64::from(k), true)]
    });
    // at 0 s, 1 s, 2 s and 3 s
    assert_eq!(count(&live, ping), 4, "{live:?}");

    // a critical beat that stops: no ping after the look that finds it (the stall needs its budget first)
    let mut w = Watch::new(every, false);
    let stopped = looks(&mut w, t0, 35, |k| {
        let moving = k < 10;
        vec![beat(
            "accept",
            State::Busy,
            if moving { u64::from(k) } else { 10 },
            true,
        )]
    });
    let hold = stopped.iter().find(|(_, a)| *a == Act::HoldPing).unwrap().0;
    assert!(
        (10..=14).contains(&hold),
        "held at look {hold}: {stopped:?}"
    );
    assert!(
        stopped.iter().all(|(k, a)| !ping(a) || *k <= hold),
        "{stopped:?}"
    );

    // a dead beat holds the ping at once
    let mut w = Watch::new(every, false);
    let dead = looks(&mut w, t0, 5, |_| vec![beat("queue", State::Dead, 3, true)]);
    assert_eq!(dead.iter().find(|(_, a)| *a == Act::HoldPing).unwrap().0, 0);

    // a beat that is not critical: no hold, the pings go on
    let mut w = Watch::new(every, false);
    let other = looks(&mut w, t0, 35, |_| {
        vec![beat("housekeeping", State::Busy, 1, false)]
    });
    assert_eq!(count(&other, |a| *a == Act::HoldPing), 0);
    assert_eq!(count(&other, ping), 4, "{other:?}");
}

/// A `Service` beat that stands still: it gives a dump, a notice and `Degraded`, and never holds the ping or counts a hang.
#[test]
fn a_stale_store_beat_dumps_and_notices_but_holds_no_ping() {
    let mut w = Watch::new(Duration::from_secs(1), false);
    let t0 = stund::real::instant();
    let acts = looks(&mut w, t0, 35, |_| {
        vec![beat_of("runtime.db", State::Busy, 5, Health::Service)]
    });
    assert_eq!(count(&acts, |a| *a == Act::Dump), 1, "{acts:?}");
    assert_eq!(count(&acts, |a| matches!(a, Act::Notice(_))), 1, "{acts:?}");
    assert_eq!(
        count(&acts, |a| *a == Act::Degraded("runtime.db")),
        1,
        "{acts:?}"
    );
    assert_eq!(count(&acts, |a| *a == Act::HoldPing), 0, "{acts:?}");
    assert_eq!(count(&acts, |a| *a == Act::CountHang), 0, "{acts:?}");
    // the next ping is due as before: at 0 s, 1 s, 2 s and 3 s
    assert_eq!(count(&acts, |a| *a == Act::Ping), 4, "{acts:?}");
    assert!(!w.stalled(), "a service stall is no episode of the process");
}

/// The same for the runners' queue, a child and a link: each name has its own episode, and none holds the ping.
#[test]
fn stale_queue_child_and_link_beats_hold_no_ping() {
    let mut w = Watch::new(Duration::from_secs(1), false);
    let t0 = stund::real::instant();
    let acts = looks(&mut w, t0, 35, |_| {
        ["runners-queue", "child", "link"]
            .map(|n| beat_of(n, State::Busy, 5, Health::Service))
            .to_vec()
    });
    for n in ["runners-queue", "child", "link"] {
        assert_eq!(count(&acts, |a| *a == Act::Degraded(n)), 1, "{n}: {acts:?}");
    }
    assert_eq!(count(&acts, |a| matches!(a, Act::Notice(_))), 3, "{acts:?}");
    assert_eq!(count(&acts, |a| *a == Act::HoldPing), 0, "{acts:?}");
    assert_eq!(count(&acts, |a| *a == Act::CountHang), 0, "{acts:?}");
    assert_eq!(count(&acts, |a| *a == Act::Ping), 4, "{acts:?}");
}

/// A `Process` beat (the control thread, a canary, the accept loop) past its budget holds the ping, as before.
#[test]
fn a_stale_canary_control_or_accept_beat_holds_the_ping() {
    for name in ["canary-0", "control", "accept"] {
        let mut w = Watch::new(Duration::from_secs(1), false);
        let acts = looks(&mut w, stund::real::instant(), 35, |_| {
            vec![beat_of(name, State::Busy, 5, Health::Process)]
        });
        assert_eq!(count(&acts, |a| *a == Act::HoldPing), 1, "{name}: {acts:?}");
        assert_eq!(
            count(&acts, |a| *a == Act::CountHang),
            1,
            "{name}: {acts:?}"
        );
        assert_eq!(
            count(&acts, |a| matches!(a, Act::Degraded(_))),
            0,
            "{name}: {acts:?}"
        );
    }
}

/// A service that moves again says `Recovered` once, and the next looks say nothing of it.
#[test]
fn a_service_that_recovers_says_recovered_once() {
    let mut w = Watch::new(Duration::from_secs(30), false);
    let acts = looks(&mut w, stund::real::instant(), 40, |k| {
        // stands still until look 15, then moves
        let progress = if k < 15 { 5 } else { 5 + u64::from(k) };
        vec![beat_of(
            "runtime.db",
            State::Busy,
            progress,
            Health::Service,
        )]
    });
    assert_eq!(
        count(&acts, |a| *a == Act::Degraded("runtime.db")),
        1,
        "{acts:?}"
    );
    assert_eq!(
        count(&acts, |a| *a == Act::Recovered("runtime.db")),
        1,
        "{acts:?}"
    );
    let degraded = acts
        .iter()
        .find(|(_, a)| matches!(a, Act::Degraded(_)))
        .unwrap()
        .0;
    let recovered = acts
        .iter()
        .find(|(_, a)| matches!(a, Act::Recovered(_)))
        .unwrap()
        .0;
    assert!(degraded < recovered, "{acts:?}");
}

/// A process stall and a service stall at the same time: the process episode owns the one dump; the service still has its
/// own notice and `Degraded`.
#[test]
fn a_process_stall_and_a_service_stall_make_one_dump() {
    let mut w = Watch::new(Duration::from_secs(30), false);
    let acts = looks(&mut w, stund::real::instant(), 35, |_| {
        vec![
            beat_of("accept", State::Busy, 5, Health::Process),
            beat_of("runtime.db", State::Busy, 5, Health::Service),
        ]
    });
    assert_eq!(count(&acts, |a| *a == Act::Dump), 1, "{acts:?}");
    assert_eq!(count(&acts, |a| matches!(a, Act::Notice(_))), 2, "{acts:?}");
    assert_eq!(
        count(&acts, |a| *a == Act::Degraded("runtime.db")),
        1,
        "{acts:?}"
    );
    assert_eq!(count(&acts, |a| *a == Act::HoldPing), 1, "{acts:?}");
}

// a look that comes long after the last (the machine slept, the container was stopped) judges nothing: the beats did not
// stand still, the process did
#[test]
fn a_pause_of_the_whole_process_is_not_a_stall() {
    let mut w = Watch::new(Duration::from_secs(30), false);
    let t0 = stund::real::instant();
    let beats = vec![beat("accept", State::Busy, 5, true)];
    assert!(
        w.look(t0, &beats).iter().all(|a| *a == Act::Ping),
        "the first look is no stall"
    );
    assert_eq!(w.look(t0 + Duration::from_secs(30), &beats), vec![]);
    // and the next looks start from there
    let next = w.look(t0 + Duration::from_secs(30) + LOOK, &beats);
    assert!(next.iter().all(|a| *a == Act::Ping), "{next:?}");
}

// a stall that clears before the service manager acts: the hang is counted when the pings stop and taken back when they
// come back, so a hub that only stuttered leaves no count
#[test]
fn a_stall_that_clears_leaves_no_hang_count() {
    let mut w = Watch::new(Duration::from_secs(1), false);
    let t0 = stund::real::instant();
    let acts = looks(&mut w, t0, 30, |k| {
        // stands still from look 2 to look 11, then moves
        let progress = if k < 2 {
            u64::from(k)
        } else if k < 12 {
            2
        } else {
            u64::from(k)
        };
        vec![beat("accept", State::Busy, progress, true)]
    });
    let at = |f: fn(&Act) -> bool| acts.iter().find(|(_, a)| f(a)).map(|(k, _)| *k);
    let counted = at(|a| *a == Act::CountHang).expect("counted");
    let taken_back = at(|a| *a == Act::UncountHang).expect("taken back");
    assert!(counted < taken_back, "{acts:?}");
    assert_eq!(count(&acts, |a| *a == Act::CountHang), 1);
    assert_eq!(count(&acts, |a| *a == Act::UncountHang), 1);
    // the ping goes on at once when the beat moves again
    let ping_after = acts
        .iter()
        .any(|(k, a)| *a == Act::Ping && *k == taken_back);
    assert!(ping_after, "{acts:?}");
}

// with three restarts of hangs in the last hour the hub only dumps and tells: it keeps pinging, so its service manager
// does not restart it a fourth time
#[test]
fn hang_restarts_stop_after_three_in_an_hour() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut hangs = Hangs::start(b, dir.path());
        let now = 1_000_000;
        assert_eq!(hangs.recent(now), 0);
        // one older than the window is not counted
        hangs.add(now - hangs::WINDOW_SECS - 5);
        for back in [3000, 2000, 10] {
            hangs.add(now - back);
        }
        assert_eq!(hangs.recent(now), hangs::LIMIT);
        hangs.remove_last();
        assert_eq!(hangs.recent(now), hangs::LIMIT - 1);
        hangs.add(now);
        assert!(hangs.recent(now) >= hangs::LIMIT);

        let mut w = Watch::new(Duration::from_secs(1), true);
        let acts = looks(&mut w, stund::real::instant(), 30, |_| {
            vec![beat("accept", State::Busy, 5, true)]
        });
        assert_eq!(count(&acts, |a| *a == Act::Dump), 1);
        assert_eq!(count(&acts, |a| matches!(a, Act::Notice(_))), 1);
        assert_eq!(count(&acts, |a| *a == Act::HoldPing), 0, "{acts:?}");
        assert_eq!(count(&acts, |a| *a == Act::CountHang), 0);
        // the pings go on through the stall: at 0 s, 1 s, 2 s
        assert_eq!(count(&acts, |a| *a == Act::Ping), 3, "{acts:?}");

        // a restart the user asks for starts the count again
        hangs.clear();
        assert_eq!(hangs.recent(now), 0);
    })
    .unwrap();
}

// launchd has no watchdog: a hub under it that stays stalled for 60 s ends itself with 75 (once), so launchd starts it
// again. At the hang limit it only dumps and tells, as under systemd; a watch not in the launchd form never ends it
#[test]
fn macos_hang_ends_with_75_at_the_hang_limit() {
    let stuck = |_| vec![beat("accept", State::Busy, 5, true)];
    let ended = |a: &Act| matches!(a, Act::ForcedEnd(_));
    let t0 = stund::real::instant();

    let mut w = Watch::new(Duration::from_secs(30), false).launchd();
    let acts = looks(&mut w, t0, 700, stuck);
    let at = acts.iter().find(|(_, a)| ended(a)).map(|(k, _)| *k);
    assert_eq!(count(&acts, ended), 1, "{acts:?}");
    assert!(
        acts.contains(&(at.unwrap(), Act::ForcedEnd(Exit::Restart))),
        "{acts:?}"
    );
    // 60 s of stall, and the stall was found at its third look
    assert!((600..=610).contains(&at.unwrap()), "ended at look {at:?}");

    // the stall clears before the limit: nothing ends
    let mut w = Watch::new(Duration::from_secs(30), false).launchd();
    let cleared = looks(&mut w, t0, 700, |k| {
        vec![beat(
            "accept",
            State::Busy,
            if k < 300 { 5 } else { u64::from(k) },
            true,
        )]
    });
    assert_eq!(count(&cleared, ended), 0, "{cleared:?}");

    // the hang count is full: dump and tell, never end
    let mut w = Watch::new(Duration::from_secs(30), true).launchd();
    let full = looks(&mut w, t0, 700, stuck);
    assert_eq!(count(&full, |a| *a == Act::Dump), 1);
    assert_eq!(count(&full, ended), 0, "{full:?}");

    // not under launchd: systemd's own watchdog ends it
    let mut w = Watch::new(Duration::from_secs(30), false);
    let systemd = looks(&mut w, t0, 700, stuck);
    assert_eq!(count(&systemd, ended), 0, "{systemd:?}");
}

// the store thread of `runtime.db` is a critical beat (its opener says so): a request that runs past its 5 s budget is a
// stall, which makes one dump, and the beat is `Busy` with the label `request` while it runs
#[test]
fn a_store_thread_past_its_budget_makes_one_dump() {
    saman::entry(|_| {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let at = dir.path().to_owned();
            let (store, h) = eykt::clock::blocking(move |b| vitni::runtime_db::open(b, &at))
                .await
                .unwrap()
                .unwrap();
            let beat = store.beat();
            assert_eq!(beat.now().state, State::Idle, "idle until a request runs");
            let (held, holding) = std::sync::mpsc::channel::<()>();
            let (release, released) = std::sync::mpsc::channel::<()>();
            let job = saman::spawn("control-test", async move {
                h.on_owner()
                    .read(move |_| {
                        saman::delivered(held.send(()), "test: the request started");
                        // a held request is the stall under test: the wait takes no token
                        saman::recv_held(&released).expect("the test releases the request");
                        Ok(())
                    })
                    .await
            });
            saman::spawn_blocking("control-test", move |b| saman::recv(b, &holding).unwrap())
                .await
                .unwrap();
            let now = beat.now();
            assert_eq!(
                (now.state, now.label, now.health),
                (State::Busy, "request", Health::Service)
            );
            let mut w = Watch::new(Duration::from_secs(30), false);
            let acts = looks(&mut w, stund::real::instant(), 100, |_| vec![beat.now()]);
            assert_eq!(count(&acts, |a| *a == Act::Dump), 1, "{acts:?}");
            release.send(()).unwrap();
            job.await.unwrap().unwrap();
            saman::spawn_blocking("control-test", move |_b| store.shutdown())
                .await
                .unwrap();
        })
    })
    .unwrap();
}

// runtime.db's open at the hub's start held past the store's budget (a slow disk): its beat exists during the open, busy
// in `open` and a `Service` one, so the watchdog says `degraded` and holds no ping (the hub is not killed)
#[test]
fn a_slow_store_at_start_is_degraded_not_killed() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let disks = urdr::disk::Disks::default();
        disks.hold_open(true);
        let (at, on) = (dir.path().to_owned(), disks.clone());
        let opener = saman::spawn_thread("control-test-open", move |b| {
            vitni::runtime_db::open_on(b, &at, &on)
        })
        .unwrap();
        skuld::wait_until("the open waits in the hold", 10, || {
            (disks.held_opens() == 1).then_some(())
        });
        let beats = disks.held_open_beats();
        let shown: Vec<_> = beats
            .iter()
            .map(|n| (n.name, n.state, n.label, n.health))
            .collect();
        assert_eq!(
            shown,
            vec![("runtime.db", State::Busy, "open", Health::Service)],
            "the store's beat is there during its open"
        );
        let mut w = Watch::new(Duration::from_secs(30), false);
        let acts = looks(&mut w, stund::real::instant(), 100, |_| {
            disks.held_open_beats()
        });
        assert_eq!(
            count(&acts, |a| *a == Act::Degraded("runtime.db")),
            1,
            "{acts:?}"
        );
        assert_eq!(count(&acts, |a| *a == Act::HoldPing), 0, "{acts:?}");
        assert_eq!(
            count(&acts, |a| matches!(a, Act::ForcedEnd(_))),
            0,
            "{acts:?}"
        );
        disks.hold_open(false);
        let (store, _h) = saman::join(b, opener).unwrap().unwrap();
        store.shutdown();
    })
    .unwrap();
}

// the datagrams of sd_notify: to a path, only with a socket named, and a watchdog meant for another pid is none
// a commit the disk holds is `Slow`, whatever its age: no dump, no notice, no held ping, and the beat names it
#[test]
fn a_slow_beat_is_never_a_stall_and_the_pings_go_on() {
    let mut w = Watch::new(Duration::from_secs(1), false);
    let acts = looks(&mut w, stund::real::instant(), 300, |_| {
        let mut b = beat("urdr-writer", State::Slow, 5, true);
        b.label = "commit";
        b.age = Duration::from_secs(3600);
        vec![b]
    });
    assert_eq!(count(&acts, |a| *a == Act::Dump), 0, "{acts:?}");
    assert_eq!(count(&acts, |a| *a == Act::HoldPing), 0, "{acts:?}");
    assert_eq!(count(&acts, |a| *a == Act::CountHang), 0, "{acts:?}");
    assert!(count(&acts, |a| *a == Act::Ping) >= 29, "{acts:?}");
}

#[test]
fn a_notifier_sends_to_the_socket_it_is_given() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("n");
    let rx = UnixDatagram::bind(&path).unwrap();
    rx.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let n = Notifier::from_vars(path.to_str(), Some("60000000"), Some("42"), 42);
    assert_eq!(n.watchdog(), Some(Duration::from_secs(60)));
    assert_eq!(n.ping_every(), Some(Duration::from_secs(30)));
    n.send("READY=1");
    let mut buf = [0u8; 64];
    let got = rx.recv(&mut buf).unwrap();
    assert_eq!(&buf[..got], b"READY=1");

    let other = Notifier::from_vars(path.to_str(), Some("60000000"), Some("7"), 42);
    assert_eq!(other.watchdog(), None);
    let none = Notifier::from_vars(None, Some("60000000"), None, 42);
    assert!(!none.active());
    // nothing is sent, and nothing fails
    none.send("READY=1");
}

fn running(b: &saman::Blocking) -> (tempfile::TempDir, std::path::PathBuf, Arc<Stop>) {
    running_with(b, Published::new("test-build"))
}

fn running_with(
    b: &saman::Blocking,
    published: Arc<Published>,
) -> (tempfile::TempDir, std::path::PathBuf, Arc<Stop>) {
    let dir = tempfile::Builder::new().prefix("c").tempdir().unwrap();
    // the socket's folder must be private
    eitri::fs::set_permissions(
        b,
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let socket = dir.path().join("hub.sock");
    let stop = Arc::new(Stop::new());
    super::start(b, &socket, dir.path(), stop.clone(), published, false).unwrap();
    (dir, runstav::paths::ctl_path(&socket), stop)
}

// the real control thread keeps the service manager's heartbeat while a critical store thread sits in a slow commit for
// longer than its budget (what stopped the first hub after an install: a long commit read as a stall held the ping, and
// systemd killed the hub 60 s later), and a stall record needs no file read on the thread
#[test]
fn the_control_thread_keeps_pinging_through_a_slow_commit() {
    saman::entry(|b| {
        let dir = tempfile::Builder::new().prefix("c").tempdir().unwrap();
        eitri::fs::set_permissions(
            b,
            dir.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let notify = dir.path().join("n");
        let rx = UnixDatagram::bind(&notify).unwrap();
        rx.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        // a watchdog of 2 s: a ping each second
        let notifier = Notifier::from_vars(notify.to_str(), Some("2000000"), Some("42"), 42);
        // the critical beat of a thread in a commit, long past its budget
        let slow = saman::beat::Beat::new(
            "test-writer",
            &["commit"],
            Duration::from_millis(50),
            Health::Service,
        );
        slow.slow(0);
        super::serve::start(
            b,
            &dir.path().join("hub.sock"),
            dir.path(),
            Arc::new(Stop::new()),
            Published::new("test-build"),
            false,
            notifier,
        )
        .unwrap();
        // more than the budget passes, and the pings come on
        let mut pings = 0;
        let mut buf = [0u8; 64];
        while pings < 3 {
            let got = rx.recv(&mut buf).unwrap();
            if &buf[..got] == b"WATCHDOG=1" {
                pings += 1;
            }
        }
        drop(slow);
    })
    .unwrap();
}

// a stall makes the stall record file, written by the record thread (the control thread reads and writes no file)
#[test]
fn a_stall_writes_the_stall_record_with_the_beats() {
    saman::entry(|b| {
        let (dir, _ctl, _stop) = running(b);
        // a critical beat that is busy and does not move past its budget
        let stuck = saman::beat::Beat::new(
            "test-stuck",
            &["work"],
            Duration::from_millis(50),
            Health::Process,
        );
        stuck.busy(0);
        let path = dir.path().join("last-stall.txt");
        let text = skuld::wait_until("the stall record", 10, || {
            eitri::read_string(b, &path, 1 << 16)
                .ok()
                .filter(|t| t.contains("test-stuck"))
        });
        assert!(text.starts_with("stall at unix "), "{text}");
        assert!(text.contains("\"stale\":true"), "{text}");
        drop(stuck);
    })
    .unwrap();
}

// a client that sends nothing holds nothing: another one is answered, and a line over the limit is closed
#[test]
fn a_silent_client_does_not_hold_the_control_thread() {
    saman::entry(|b2| {
        let (_dir, ctl, _stop) = running(b2);
        let silent = eitri::socket::connect_unix(b2, &ctl).unwrap();
        let pong = client::ask(b2, &ctl, "ping", Duration::from_secs(10)).unwrap();
        assert_eq!(pong["pong"], true, "{pong}");
        assert_eq!(pong["pid"], std::process::id());
        let status = client::ask(b2, &ctl, "status", Duration::from_secs(10)).unwrap();
        assert_eq!(status["build"], "test-build");
        let names: Vec<&str> = status["beats"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|b| b["name"].as_str())
            .collect();
        assert!(names.contains(&"control"), "{names:?}");
        // a method it does not have is refused, not ignored
        let err = client::ask(b2, &ctl, "shutdown", Duration::from_secs(10)).unwrap_err();
        assert!(err.message().contains("unknown-method"), "{err}");
        drop(silent);
    })
    .unwrap();
}

// `memory` counts on a thread of its own: an owner whose count waits holds no other answer
#[test]
fn a_busy_owner_does_not_hold_the_control_thread() {
    saman::entry(|b| {
        let published = Published::new("test-build");
        let (_dir, ctl, _stop) = running_with(b, published.clone());
        let (entered, inside) = std::sync::mpsc::channel::<()>();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let released = std::sync::Mutex::new(released);
        let _held = published.memory.owner("slow test owner", move || {
            entered.send(()).ok()?;
            // the test sends, or drops the sender when it fails
            saman::recv_held(&saman::lock(&released)).ok()?;
            Some(7)
        });
        let at = ctl.clone();
        let asker = saman::spawn_thread("asks-memory", move |b| {
            client::ask(b, &at, "memory", Duration::from_secs(30))
        })
        .unwrap();
        saman::recv_timeout(b, &inside, Duration::from_secs(10)).expect("`memory` asks the owner");
        let began = stund::real::instant();
        client::ask(b, &ctl, "ping", Duration::from_secs(5)).unwrap();
        let took = began.elapsed();
        assert!(took < Duration::from_millis(100), "{took:?}");
        release.send(()).unwrap();
        let answer = saman::join(b, asker).unwrap().unwrap();
        assert_eq!(answer["pid"], std::process::id(), "{answer}");
        assert!(
            answer["owners"].as_array().is_some_and(|all| all
                .iter()
                .any(|o| o == &serde_json::json!({"name": "slow test owner", "bytes": 7}))),
            "{answer}"
        );
    })
    .unwrap();
}

// a `Service` beat that stands still shows in the control socket's `status` as `degraded`, the hub stays `ok` for
// `health` (no process fault), and the name leaves the list when the part moves on
#[test]
fn a_stuck_service_shows_degraded_in_status_and_clears_when_it_moves() {
    saman::entry(|b| {
        let (_dir, ctl, _stop) = running(b);
        let svc = saman::beat::Beat::new(
            "test-store",
            &["work"],
            Duration::from_millis(50),
            Health::Service,
        );
        let degraded = || -> Vec<String> {
            client::ask(b, &ctl, "status", Duration::from_secs(10)).unwrap()["degraded"]
                .as_array()
                .expect("status has a `degraded` list")
                .iter()
                .filter_map(|n| n.as_str().map(String::from))
                .collect()
        };
        assert!(degraded().is_empty(), "nothing stands still at the start");
        svc.busy(0);
        skuld::wait_until("the store is degraded", 10, || {
            degraded().contains(&"test-store".to_string()).then_some(())
        });
        let health = client::ask(b, &ctl, "health", Duration::from_secs(10)).unwrap();
        assert_eq!(
            health["ok"], true,
            "a service stall is no process fault: {health}"
        );
        svc.idle();
        skuld::wait_until("the store is no longer degraded", 10, || {
            degraded().is_empty().then_some(())
        });
        drop(svc);
    })
    .unwrap();
}

// `stop` and `restart` ask the hub's one stop request
#[test]
fn stop_and_restart_ask_the_hub_to_end() {
    saman::entry(|b| {
        let (_dir, ctl, stop) = running(b);
        assert_eq!(stop.asked(), None);
        client::ask(b, &ctl, "stop", Duration::from_secs(10)).unwrap();
        assert_eq!(stop.asked(), Some(false));
        client::ask(b, &ctl, "restart", Duration::from_secs(10)).unwrap();
        assert_eq!(stop.asked(), Some(true));
        // a stop never takes a restart back
        client::ask(b, &ctl, "stop", Duration::from_secs(10)).unwrap();
        assert_eq!(stop.asked(), Some(true));
    })
    .unwrap();
}

/// A runners queue with 7 messages waiting, and 3 batches behind its writer.
struct Waiting;

impl crate::host::QueueDump for Waiting {
    fn owner_report(&self) -> saman::owner::ReportNow {
        saman::owner::ReportNow {
            phase: saman::owner::Phase::Tick,
            since_ms: 0,
            age_ms: 0,
            depth: 7,
            oldest_wait_ms: 0,
            head_wait_ms: 0,
            last_batch_ms: 0,
            batches: 0,
            behind_depth: 3,
            behind_age_ms: 250,
        }
    }

    fn owner_kinds(&self) -> String {
        String::new()
    }

    fn recent_frames(&self) -> Vec<String> {
        Vec::new()
    }
}

// a process with no runners queue says null, never 0; one that has it says how long it is now, with nothing published
#[test]
fn the_status_reads_the_queue_of_its_own_process() {
    saman::entry(|b| {
        let (_dir, ctl, _stop) = running(b);
        let status = || client::ask(b, &ctl, "status", Duration::from_secs(10)).unwrap();
        let none = status();
        assert_eq!(none["runners_queue"], serde_json::Value::Null, "{none}");
        assert_eq!(none["jobs_writer"], serde_json::Value::Null, "{none}");
        crate::stacks::set_queue(Arc::new(|| Some(Arc::new(Waiting))));
        let open = status();
        assert_eq!(open["runners_queue"], 7, "{open}");
        assert_eq!(open["jobs_writer"]["depth"], 3, "{open}");
        assert_eq!(open["jobs_writer"]["age_ms"], 250, "{open}");
    })
    .unwrap();
}
