//! The queue on events, over random sequences (runners repair batch 5): the queue that places only when a message asked
//! for it ([`Queue::batch_end`]) and wakes only for its one deadline, and an oracle queue that places after every message,
//! are given the same messages. They place every job on the same machine after each one: the filter that decides which
//! messages ask (a `ready` whose placement key did not change, a `room` that changed nothing, a sign of life) never
//! hides a start. test-pattern: [D] property, a temp `jobs.db` per case.

use super::*;
use forseti::attempt::{RoomView, Version};
use proptest::prelude::*;

/// One message of a random sequence.
#[derive(Clone, Debug)]
enum Op {
    /// A job of priority PRIO (an index into the priorities) that needs at least MEM MiB.
    Submit { prio: u8, mem: u16 },
    /// Runner `r1`'s `ready`: the battery, whether its slot and image are warm, and a figure that only a view reads.
    Ready {
        battery: bool,
        warm: bool,
        figure: u16,
    },
    /// Runner `r1`'s room is FREE MiB (a newer version, as a runner says after a change).
    Room { free: u16 },
    /// The same room again with a newer version: a runner that says nothing new.
    SameRoom,
    /// The oldest job placed on `r1` ends.
    Finish,
    /// A sign of life: no state that placement reads.
    Alive,
    /// SECS seconds pass.
    Advance { secs: u8 },
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        4 => (0u8..4, 1u16..9000).prop_map(|(prio, mem)| Op::Submit { prio, mem }),
        4 => (any::<bool>(), any::<bool>(), 0u16..4000)
            .prop_map(|(battery, warm, figure)| Op::Ready { battery, warm, figure }),
        3 => (0u16..30000).prop_map(|free| Op::Room { free }),
        2 => Just(Op::SameRoom),
        3 => Just(Op::Finish),
        2 => Just(Op::Alive),
        2 => (1u8..40).prop_map(|secs| Op::Advance { secs }),
    ]
}

/// One queue of the pair, with what the sequence has given it.
struct Side {
    q: TestQueue,
    _rx: mpsc::UnboundedReceiver<LinkEvent>,
    _dir: tempfile::TempDir,
    version: u64,
    free_mib: i64,
}

fn side(b: &saman::Blocking) -> Side {
    let dir = tempfile::tempdir().unwrap();
    // the local slot is held, so every job goes to `r1` or waits
    let (q, rx) = test_queue(b, dir.path(), None, true);
    add(&q, "r1", 600);
    let f = Frame::HelloOk {
        version: PROTO_VERSION,
        bundle: String::new(),
        hub_id: "h".into(),
        runner_id: String::new(),
        boot_id: String::new(),
        linger: true,
        attempts: vec![],
        missing: vec![],
        ceiling_mib: 0,
    };
    frame(&q, "r1", f, 100);
    let mut s = Side {
        q,
        _rx: rx,
        _dir: dir,
        version: 0,
        free_mib: 8000,
    };
    s.say_room(8000, 100);
    s
}

impl Side {
    /// Runner `r1` says its room: FREE_MIB, as a version newer than any before.
    fn say_room(&mut self, free_mib: i64, now: u64) {
        self.version += 1;
        self.free_mib = free_mib;
        let room = RoomView {
            version: Version {
                epoch: 1,
                counter: self.version,
            },
            free_mib,
            stopped: false,
            held: vec![],
            waits: vec![],
            disk: None,
            disk_waits: vec![],
            wanted: vec![],
        };
        send_room(&self.q, "r1", room, now);
    }

    fn ready(&self, battery: bool, warm: bool, figure: u16, now: u64) {
        let name = "r1".to_string();
        let running = self.q.core(move |st| st.attempts.held(&name));
        let f = Frame::Ready {
            mem_available_mib: 4000 + u64::from(figure),
            free_cpu: 8.0,
            psi: Default::default(),
            running,
            slots: if warm { vec!["slot-a".into()] } else { vec![] },
            images: if warm { vec![IMG.into()] } else { vec![] },
            on_battery: battery,
            sampled_ms: u64::from(figure),
            ours_mib: 0,
            others_mib: 0,
            mode: forseti::ceiling::Mode::Away,
        };
        frame(&self.q, "r1", f, now);
    }

    /// The attempt of JOB, offered to `r1`, admitted, started and ended with a pass, as the runner's frames say it.
    fn finish(&self, job: &str, now: u64) {
        let r = current(&self.q, job);
        let grant = forseti::Grant {
            cores: 1,
            mem_cap_mib: 256,
            reserve_mib: 256,
        };
        frame(
            &self.q,
            "r1",
            Frame::Admit {
                r: r.clone(),
                grant,
            },
            now,
        );
        started(&self.q, "r1", &r, now);
        frame(
            &self.q,
            "r1",
            Frame::Finished {
                r,
                result: json!({ "verdict": "Pass" }),
            },
            now,
        );
    }

    fn machine(&self, job: &str) -> Option<String> {
        self.q.row_on_owner(job).and_then(|r| r.machine)
    }
}

/// The priorities a random job takes.
const PRIORITIES: [Priority; 4] = [Priority::P1, Priority::P2, Priority::P3, Priority::P5];

proptest! {
    #![proptest_config(ProptestConfig { cases: 24, ..ProptestConfig::default() })]

    // [D] property: after each message, the queue that places only when asked puts every job where the queue that places
    // after every message puts it; and when the sequence ends, a pass forced on it places nothing more
    #[test]
    fn placing_on_events_places_what_placing_after_every_message_places(
        ops in proptest::collection::vec(op(), 1..40)
    ) {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let (mut a, mut o) = (side(b), side(b));
                // the first pass of each: the hello and the room ask for it
                let mut now = 100u64;
                a.q.batch_end(now);
                o.q.tick(now);
                let (mut jobs, mut placed): (Vec<String>, Vec<String>) = (vec![], vec![]);
                let mut ended: Vec<String> = vec![];
                for (n, op) in ops.iter().enumerate() {
                    match op {
                        Op::Submit { prio, mem } => {
                            let id = format!("x{n}");
                            for s in [&a, &o] {
                                s.q.submit_on_owner(
                                    job(&id, PRIORITIES[usize::from(*prio)], u64::from(*mem)),
                                    now,
                                );
                            }
                            jobs.push(id);
                        }
                        Op::Ready { battery, warm, figure } => {
                            a.ready(*battery, *warm, *figure, now);
                            o.ready(*battery, *warm, *figure, now);
                        }
                        Op::Room { free } => {
                            a.say_room(i64::from(*free), now);
                            o.say_room(i64::from(*free), now);
                        }
                        Op::SameRoom => {
                            let free = a.free_mib;
                            a.say_room(free, now);
                            o.say_room(free, now);
                        }
                        Op::Finish => {
                            // the oracle's own word says which job: the pair has the same state to this point
                            if let Some(id) = placed.first().cloned() {
                                a.finish(&id, now);
                                o.finish(&id, now);
                                placed.remove(0);
                                ended.push(id);
                            }
                        }
                        Op::Alive => {
                            for s in [&a, &o] {
                                let r = JobRef {
                                    job: "none".into(),
                                    attempt: 1,
                                    nonce: Nonce([9; 16]),
                                };
                                frame(&s.q, "r1", Frame::Active { r, cpu: true }, now);
                            }
                        }
                        Op::Advance { secs } => now += u64::from(*secs),
                    }
                    // the clock task's part: the deadline passed, so the owner is told
                    if a.q.next_due_on_owner(now).is_some_and(|d| d <= now) {
                        a.q.due(now);
                    }
                    a.q.batch_end(now);
                    o.q.tick(now);
                    for id in &jobs {
                        assert_eq!(
                            a.machine(id),
                            o.machine(id),
                            "after message {n} ({op:?}) job {id} is placed differently"
                        );
                        if o.machine(id).as_deref() == Some("r1")
                            && !placed.contains(id)
                            && !ended.contains(id)
                        {
                            placed.push(id.clone());
                        }
                    }
                }
                // nothing a forced pass would place was left waiting
                a.q.tick(now);
                for id in &jobs {
                    assert_eq!(
                        a.machine(id),
                        o.machine(id),
                        "a forced pass at the end places {id} apart from the oracle"
                    );
                }
            })
        })
        .unwrap();
    }
}
