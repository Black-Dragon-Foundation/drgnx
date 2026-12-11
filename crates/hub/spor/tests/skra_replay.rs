//! A recorded `skra` log, replayed through the engine: the events of a log in log order, and in a shuffled causal order,
//! give one text; and a log with no concurrency gives the text that `vefr` makes by applying its edits one by one.
//!
//! test-pattern: pure (D) with a seeded generator.

use std::collections::BTreeMap;

use skra::{DocId, Event, EventId, Op, Record, Version, WriterId, decode, encode, frame, unframe};
use spor::egwalker::{Frontier, Graph, ListOp, Lv, XfOp};
use vefr::{Buffer, Edit, Stamp, WriterKey};

struct Rng(u64);

impl Rng {
    fn next(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) as usize % n
    }
}

fn wk(id: &EventId) -> WriterKey {
    WriterKey(id.writer.0)
}

/// A graph built from events, with the chars of each local version (a delete's local versions hold `'\0'`).
struct Replay {
    g: Graph,
    chars: Vec<char>,
    last: BTreeMap<EventId, Lv>,
}

impl Replay {
    fn new() -> Replay {
        Replay {
            g: Graph::new(),
            chars: Vec::new(),
            last: BTreeMap::new(),
        }
    }

    fn add(&mut self, ev: &Event) {
        let mut pf: Vec<Lv> = ev.parents.0.iter().map(|p| self.last[p]).collect();
        pf.sort();
        let (op, text) = match &ev.op {
            Op::Insert { pos, text, .. } => (
                ListOp::Ins {
                    pos: *pos,
                    len: text.chars().count(),
                },
                text.clone(),
            ),
            Op::Delete { pos, len, .. } => (
                ListOp::Del {
                    pos: *pos,
                    len: *len,
                },
                "\0".repeat(*len),
            ),
            other => panic!("a text log holds text ops only, got {other:?}"),
        };
        let at = self
            .g
            .add(wk(&ev.id), ev.id.seq, &Frontier(pf), op)
            .expect("add");
        self.chars.extend(text.chars());
        self.last.insert(ev.id, at.0[0]);
    }

    fn text_at(&self, v: &Frontier) -> Vec<char> {
        let ops = self
            .g
            .transform(&Frontier::root(), v, 0)
            .expect("transform");
        let mut t: Vec<char> = Vec::new();
        for op in ops {
            match op {
                XfOp::Ins { pos, lv, len } => {
                    let f = lv.0 as usize;
                    t.splice(pos..pos, self.chars[f..f + len].iter().copied());
                }
                XfOp::Del { pos, len, .. } => {
                    t.drain(pos..pos + len);
                }
            }
        }
        t
    }
}

/// `n` events by 3 writers; with `linear` each follows the one before, else each follows one or two earlier events.
fn script(seed: u64, n: usize, linear: bool) -> Vec<Event> {
    let mut rng = Rng(seed);
    let mut r = Replay::new();
    let mut evs: Vec<Event> = Vec::new();
    let mut seqs = [0u64; 3];
    for i in 0..n {
        let w = rng.next(3);
        seqs[w] += 1;
        let id = EventId {
            writer: WriterId([w as u8 + 1; 16]),
            seq: seqs[w],
        };
        let mut parents: Vec<EventId> = Vec::new();
        if i > 0 {
            if linear {
                parents.push(evs[i - 1].id);
            } else {
                parents.push(evs[rng.next(i)].id);
                if rng.next(3) == 0 {
                    parents.push(evs[rng.next(i)].id);
                }
            }
        }
        let version = Version::of(parents);
        let at = Frontier({
            let mut v: Vec<Lv> = version.0.iter().map(|p| r.last[p]).collect();
            v.sort();
            v
        });
        let text = r.text_at(&at);
        let op = if text.is_empty() || rng.next(4) != 0 {
            let k = 1 + rng.next(4);
            let ins: String = (0..k)
                .map(|j| char::from_u32(0x100 + (i * 4 + j) as u32).expect("a char"))
                .collect();
            Op::Insert {
                doc: DocId(1),
                pos: rng.next(text.len() + 1),
                text: ins,
            }
        } else {
            let pos = rng.next(text.len());
            let len = 1 + rng.next((text.len() - pos).min(3));
            Op::Delete {
                doc: DocId(1),
                pos,
                len,
                text: text[pos..pos + len].iter().collect(),
            }
        };
        let ev = Event {
            id,
            parents: version,
            task: None,
            time_ms: i as u64,
            op,
        };
        r.add(&ev);
        evs.push(ev);
    }
    evs
}

/// The log as a file holds it: every event framed, one after the other.
fn write_log(evs: &[Event]) -> Vec<u8> {
    let mut file = Vec::new();
    for ev in evs {
        let mut payload = Vec::new();
        encode(&Record::Event(ev.clone()), &mut payload);
        frame(&payload, &mut file);
    }
    file
}

fn read_log(mut file: &[u8]) -> Vec<Event> {
    let mut evs = Vec::new();
    while let Some((payload, n)) = unframe(file) {
        match decode(payload).expect("a record") {
            Record::Event(ev) => evs.push(ev),
            other => panic!("only events in this log, got {other:?}"),
        }
        file = &file[n..];
    }
    assert!(file.is_empty(), "the whole log was read");
    evs
}

fn causal_shuffle(evs: &[Event], seed: u64) -> Vec<usize> {
    let mut rng = Rng(seed);
    let mut done: BTreeMap<EventId, bool> = BTreeMap::new();
    let mut order = Vec::new();
    let mut left: Vec<usize> = (0..evs.len()).collect();
    while !left.is_empty() {
        let ready: Vec<usize> = left
            .iter()
            .copied()
            .filter(|i| evs[*i].parents.0.iter().all(|p| done.contains_key(p)))
            .collect();
        let pick = ready[rng.next(ready.len())];
        done.insert(evs[pick].id, true);
        left.retain(|i| *i != pick);
        order.push(pick);
    }
    order
}

#[test]
fn skra_log_replay_matches_linear_apply() {
    // a log with no concurrency: the engine's text is what `vefr` makes by applying the edits one by one
    let linear = script(11, 300, true);
    let log = read_log(&write_log(&linear));
    assert_eq!(log, linear, "the log reads back as written");
    let mut r = Replay::new();
    let mut buf = Buffer::from_bytes(b"");
    for ev in &log {
        r.add(ev);
        let edit = match &ev.op {
            Op::Insert { pos, text, .. } => Edit {
                at: *pos,
                del: 0,
                ins: text.clone(),
            },
            Op::Delete { pos, len, .. } => Edit {
                at: *pos,
                del: *len,
                ins: String::new(),
            },
            other => panic!("text ops only, got {other:?}"),
        };
        buf.apply(
            edit,
            Stamp {
                writer: wk(&ev.id),
                seq: ev.id.seq,
            },
        )
        .expect("vefr applies the edit");
    }
    let got: String = r.text_at(r.g.frontier()).into_iter().collect();
    assert_eq!(got, buf.slice(0..buf.len_chars()));
}

#[test]
fn a_log_with_concurrent_writers_replays_the_same_in_log_order_and_in_shuffled_causal_order() {
    for seed in [1u64, 2, 3] {
        let evs = script(seed, 250, false);
        let log = read_log(&write_log(&evs));
        assert_eq!(log, evs);
        let mut a = Replay::new();
        for ev in &log {
            a.add(ev);
        }
        let want: Vec<char> = a.text_at(a.g.frontier());
        for k in 0..4 {
            let mut b = Replay::new();
            for i in causal_shuffle(&log, seed * 100 + k) {
                b.add(&log[i]);
            }
            assert_eq!(b.text_at(b.g.frontier()), want, "seed {seed}, shuffle {k}");
        }
    }
}
