//! The tests of the id of an agent outside drgnx: every name of an agent is one record, a doubt makes a new record.
//!
//! test-pattern: property (random orders of events) and table (one case for each rule)

use std::collections::{BTreeMap, BTreeSet, HashSet};

use proptest::prelude::*;
use urdr::Connection;

use super::*;
use crate::store::tests::{db7, tx_of};

/// The process table and what the hub saw end, as a test says.
#[derive(Default)]
struct Procs {
    alive: BTreeMap<u32, Option<f64>>,
    broken: HashSet<String>,
}

impl Processes for Procs {
    fn ended(&self, pid: u32, start: Option<f64>) -> Option<bool> {
        match (self.alive.get(&pid), start) {
            (None, _) => Some(true),
            (Some(Some(now)), Some(was)) => Some(now.to_bits() != was.to_bits()),
            _ => None,
        }
    }

    fn broken(&self, name: &str) -> bool {
        self.broken.contains(name)
    }
}

impl Procs {
    fn start(&mut self, p: &Process) {
        self.alive.insert(p.pid, p.start);
    }

    fn end(&mut self, p: &Process) {
        self.alive.remove(&p.pid);
        self.broken.insert(p.name.clone());
    }
}

fn process(pid: u32) -> Process {
    Process {
        name: format!("ext:claude:{pid}-h{pid}"),
        pid,
        start: Some(1000.5 + f64::from(pid)),
    }
}

fn hashless(pid: u32) -> Process {
    Process {
        name: format!("ext:claude:{pid}"),
        pid,
        start: None,
    }
}

/// A call of the main agent of P in SESSION, as a mark says it.
fn seen(p: &Process, session: &str) -> Seen {
    Seen {
        kind: "claude".into(),
        project: Some("project:p1".into()),
        process: p.clone(),
        session: Some(session.into()),
        main_mark: true,
        helper: None,
        boot: "boot1".into(),
        nested: Some(false),
    }
}

fn helper(p: &Process, session: &str, agent_id: &str) -> Seen {
    Seen {
        main_mark: false,
        helper: Some(Helper {
            agent_id: agent_id.into(),
            agent_type: Some("trial-helper".into()),
        }),
        ..seen(p, session)
    }
}

struct World {
    c: Connection,
    procs: Procs,
}

impl World {
    fn new() -> World {
        World {
            c: db7(),
            procs: Procs::default(),
        }
    }

    /// The call S in a tx of its own, as the writer runs it.
    fn see(&mut self, s: &Seen) -> Found {
        self.procs.start(&s.process);
        let mut tx = tx_of(&mut self.c);
        let found = agent_seen_as(&mut tx, s, &self.procs).unwrap();
        tx.commit_for_test().unwrap();
        found
    }

    fn end(&mut self, p: &Process) {
        self.procs.end(p);
    }

    fn check(&self) -> Vec<String> {
        check(&self.c, &self.procs).unwrap()
    }

    fn aliases(&self, id: &str) -> Vec<String> {
        listed(&self.c, &[id.to_owned()]).unwrap()[0]
            .aliases
            .clone()
    }

    fn count(&self) -> i64 {
        self.c
            .query_row(
                "select count(*) from entity where kind = 'session'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }
}

// ---- the random test ----

#[derive(Clone, Debug)]
enum Op {
    Call {
        slot: usize,
        session: usize,
        helper: Option<usize>,
        main: bool,
        nested: bool,
    },
    /// The agent process of the slot ends; the next call of the slot is a new process.
    Crash {
        slot: usize,
    },
    HubRestart,
}

fn op() -> impl Strategy<Value = Op> {
    let call = (
        0..3usize,
        0..4usize,
        prop::option::of(0..2usize),
        any::<bool>(),
        prop::bool::weighted(0.15),
    )
        .prop_map(|(slot, session, helper, main, nested)| Op::Call {
            slot,
            session,
            helper,
            main,
            nested,
        });
    prop_oneof![
        6 => call,
        2 => (0..3usize).prop_map(|slot| Op::Crash { slot }),
        1 => Just(Op::HubRestart),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn no_order_of_events_gives_two_live_processes_one_id(
        ops in prop::collection::vec(op(), 1..40),
        hashless_slot in prop::option::of(0..3usize),
    ) {
        let mut w = World::new();
        let mut next_pid = 100u32;
        let mut slots: Vec<Option<Process>> = vec![None; 3];
        let mut boot = 1;
        // the main id that the live process of a slot had at its last call
        let mut had: Vec<Option<String>> = vec![None; 3];
        for o in ops {
            match o {
                Op::Call { slot, session, helper: h, main, nested } => {
                    let p = slots[slot].get_or_insert_with(|| {
                        next_pid += 1;
                        if hashless_slot == Some(slot) { hashless(next_pid) } else { process(next_pid) }
                    }).clone();
                    let mut s = match h {
                        Some(h) => helper(&p, &format!("s{session}"), &format!("a{h}")),
                        None => seen(&p, &format!("s{session}")),
                    };
                    s.main_mark &= main;
                    s.boot = format!("boot{boot}");
                    s.nested = Some(nested);
                    let found = w.see(&s);
                    if let Some(old) = &had[slot] {
                        prop_assert_eq!(old, &found.main, "a live process keeps its id");
                    }
                    had[slot] = Some(found.main.clone());
                    prop_assert!(w.aliases(&found.main).contains(&p.name));
                    prop_assert_eq!(found.id == found.main, h.is_none());
                }
                Op::Crash { slot } => {
                    if let Some(p) = slots[slot].take() {
                        w.end(&p);
                        had[slot] = None;
                    }
                }
                Op::HubRestart => {
                    boot += 1;
                    w.procs.broken.clear();
                    // a process with no start time is not known again after a restart
                    if let Some(i) = hashless_slot {
                        had[i] = None;
                    }
                }
            }
            prop_assert_eq!(w.check(), Vec::<String>::new());
            let live: Vec<&String> = had.iter().flatten().collect();
            let distinct: BTreeSet<&&String> = live.iter().collect();
            prop_assert_eq!(distinct.len(), live.len(), "two live processes share an id");
        }
    }
}

// ---- one case for each rule ----

#[test]
fn one_agent_keeps_its_id_over_reconnect_hub_restart_and_clear() {
    let mut w = World::new();
    let p = process(1);
    let main1 = w.see(&seen(&p, "239156a6"));
    // a reconnect of the bridge, then a restart of the hub
    assert_eq!(w.see(&seen(&p, "239156a6")).id, main1.id);
    let mut after = seen(&p, "239156a6");
    after.boot = "boot2".into();
    assert_eq!(w.see(&after).id, main1.id);
    // `clear-1`: `/clear` makes a new session id in the same process
    assert_eq!(w.see(&seen(&p, "dbbb57ba")).id, main1.id);
    assert_eq!(
        w.aliases(&main1.id),
        [
            p.name.as_str(),
            "session claude:239156a6",
            "session claude:dbbb57ba"
        ]
    );
    assert_eq!(w.count(), 1);
}

#[test]
fn a_helper_keeps_its_id_over_a_clear_and_a_resume() {
    let mut w = World::new();
    let p = process(1);
    let main = w.see(&seen(&p, "239156a6"));
    let a = w.see(&helper(&p, "239156a6", "a75e43e3f7872120e"));
    let bg = w.see(&helper(&p, "239156a6", "ae3034d3539bc4351"));
    assert_ne!(a.id, bg.id);
    assert_eq!(a.main, main.id);
    // the helper is resumed
    assert_eq!(w.see(&helper(&p, "239156a6", "a75e43e3f7872120e")).id, a.id);
    // `clear`, then the background helper under the new session id (`bg-3`)
    w.see(&seen(&p, "dbbb57ba"));
    assert_eq!(
        w.see(&helper(&p, "dbbb57ba", "ae3034d3539bc4351")).id,
        bg.id
    );
    // and after a resume of the session in a new process
    w.end(&p);
    let p2 = process(2);
    assert_eq!(w.see(&seen(&p2, "dbbb57ba")).id, main.id);
    assert_eq!(
        w.see(&helper(&p2, "dbbb57ba", "ae3034d3539bc4351")).id,
        bg.id
    );
    assert_eq!(w.check(), Vec::<String>::new());
}

#[test]
fn a_resumed_session_goes_on_as_the_same_agent_when_its_process_ended() {
    let mut w = World::new();
    let p = process(1);
    let main = w.see(&seen(&p, "s1"));
    let h = w.see(&helper(&p, "s1", "h1"));
    w.end(&p);
    let p2 = process(2);
    let back = w.see(&seen(&p2, "s1"));
    assert_eq!(back.id, main.id);
    assert_eq!(back.resumed_from, std::slice::from_ref(&p.name));
    assert_eq!(w.see(&helper(&p2, "s1", "h1")).id, h.id);
    assert!(w.aliases(&main.id).contains(&p2.name));
}

#[test]
fn the_same_session_in_two_programs_is_two_agents() {
    let mut w = World::new();
    let (p, q) = (process(1), process(2));
    let a = w.see(&seen(&p, "s1"));
    let b = w.see(&seen(&q, "s1"));
    assert_ne!(a.id, b.id);
    assert!(
        w.aliases(&a.id)
            .contains(&"session claude:s1 shared".into())
    );
    assert!(!w.aliases(&b.id).iter().any(|x| x.starts_with("session")));
    // the next resume of the shared session is a new agent too
    w.end(&p);
    w.end(&q);
    let r = w.see(&seen(&process(3), "s1"));
    assert!(r.id != a.id && r.id != b.id);
    assert_eq!(w.check(), Vec::<String>::new());
}

#[test]
fn a_session_of_another_agent_stays_with_that_agent() {
    let mut w = World::new();
    let (p, q) = (process(1), process(2));
    let a = w.see(&seen(&p, "s1"));
    let b = w.see(&seen(&q, "s2"));
    // `/resume` in the program of b to the session of a
    assert_eq!(w.see(&seen(&q, "s1")).id, b.id);
    assert!(
        w.aliases(&a.id)
            .contains(&"session claude:s1 shared".into())
    );
    assert!(!w.aliases(&b.id).iter().any(|x| x.contains("claude:s1")));
    assert_eq!(w.check(), Vec::<String>::new());
}

#[test]
fn an_old_session_from_before_a_clear_makes_a_new_agent() {
    let mut w = World::new();
    let p = process(1);
    let a = w.see(&seen(&p, "s1"));
    w.see(&seen(&p, "s2"));
    w.end(&p);
    let old = w.see(&seen(&process(2), "s1"));
    assert_ne!(old.id, a.id);
    // the newest session still joins
    assert_eq!(w.see(&seen(&process(3), "s2")).id, a.id);
    assert_eq!(w.check(), Vec::<String>::new());
}

#[test]
fn a_process_with_no_start_time_is_not_joined_after_a_restart() {
    let mut w = World::new();
    let p = hashless(7);
    let a = w.see(&seen(&p, "s1"));
    assert_eq!(w.see(&seen(&p, "s1")).id, a.id);
    let mut after = seen(&p, "s1");
    after.boot = "boot2".into();
    w.procs.broken.clear();
    assert_ne!(w.see(&after).id, a.id);
    // nor after the hub saw it end: the number is used again
    let q = hashless(8);
    let b = w.see(&seen(&q, "s9"));
    w.end(&q);
    assert_ne!(w.see(&seen(&q, "s9")).id, b.id);
}

#[test]
fn a_resume_that_an_agent_started_is_a_new_agent() {
    for nested in [Some(true), None] {
        let mut w = World::new();
        let p = process(1);
        let a = w.see(&seen(&p, "s1"));
        w.end(&p);
        let mut s = seen(&process(2), "s1");
        s.nested = nested;
        assert_ne!(w.see(&s).id, a.id, "{nested:?}");
        assert_eq!(w.check(), Vec::<String>::new());
    }
}

#[test]
fn a_task_claim_uses_the_agents_one_record() {
    use crate::tracker::tests::Fx;

    let mut fx = Fx::new();
    let p = process(5);
    let procs = Procs::default();
    let meta = fx.agent("x").tx_meta("test");
    let found = fx.write(meta, |tx| {
        Ok(agent_seen_as(tx, &seen(&p, "s1"), &procs).unwrap())
    });
    let caller = crate::scope::Caller {
        actor: p.name.clone(),
        session: Some(p.name.clone()),
        ..fx.agent("x")
    };
    let task = fx.task(&caller, "one");
    fx.claim(&caller, &task);
    let sources: Vec<String> = fx
        .c
        .prepare("select s.id from link l join entity s on s.n = l.src where l.kind = 'works_on'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(sources, [found.id]);
}

#[test]
fn two_profiles_have_their_own_agents() {
    // two hub stores: the same process number and session in each
    let (mut a, mut b) = (World::new(), World::new());
    let p = process(1);
    let in_a = a.see(&seen(&p, "s1"));
    let in_b = b.see(&seen(&p, "s1"));
    assert!(
        listed(&b.c, std::slice::from_ref(&in_a.id))
            .unwrap()
            .is_empty()
    );
    assert!(listed(&a.c, &[in_b.id]).unwrap().is_empty());
}

/// COUNT records of agents, each with a process and a session of its own.
fn agents(w: &mut World, count: u32) {
    let mut tx = tx_of(&mut w.c);
    for i in 0..count {
        let d = Data {
            kind: "claude".into(),
            outside: true,
            aliases: vec![
                Alias::Process {
                    name: format!("ext:claude:{i}-abcdef"),
                    pid: i,
                    start: Some(f64::from(i)),
                    boot: "boot1".into(),
                },
                Alias::Session {
                    id: format!("claude:239156a6-2f0e-4a63-9d0e-{i:012}"),
                    shared: false,
                },
            ],
            ..Data::default()
        };
        create(&mut tx, "Claude", &d).unwrap();
    }
    tx.commit_for_test().unwrap();
}

/// The way of the search, with no clock: the store does the matching, so only the rows that hold the name reach the hub,
/// and it is one pass over the table with nothing sorted or joined on the side.
#[test]
fn the_search_for_an_agent_reads_only_the_rows_that_hold_its_name() {
    let mut w = World::new();
    agents(&mut w, 200);
    let key = "claude:239156a6-2f0e-4a63-9d0e-000000000077";
    assert_eq!(rows_holding(&w.c, key).unwrap().len(), 1);
    let mut st =
        w.c.prepare(&format!("explain query plan {HOLDING}"))
            .unwrap();
    let plan: Vec<String> = st
        .query_map(["x"], |r| r.get(3))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(plan, ["SCAN entity"]);
}

#[test]
#[ignore = "timing: ten_thousand_agents_are_searched_in_five_ms"]
fn ten_thousand_agents_are_searched_in_five_ms() {
    let mut w = World::new();
    agents(&mut w, 10_000);
    let key = "claude:239156a6-2f0e-4a63-9d0e-000000007777";
    let best = (0..5)
        .map(|_| {
            let t = stund::Instant::now();
            assert_eq!(holding(&w.c, key).unwrap().len(), 1);
            t.elapsed()
        })
        .min()
        .unwrap();
    annall::out_line(&format!("MEASURE search of 10000 agents: {best:?}"));
    assert!(best < std::time::Duration::from_millis(5), "{best:?}");
}
