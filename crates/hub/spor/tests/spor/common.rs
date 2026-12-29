//! What the store's tests share: a store in a temporary folder, authors who write events against their own view of each
//! document, and the offline-hour scene.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use hulda::Secret;
use skra::{DocId, Event, EventId, Op, StreamId, TaskId, Version, WriterId};
use spor::{Cause, Store, TakeFrom, WriterKind, WriterSpec};
use straumr::Bus;

/// Branch `name` of the one repository of these tests.
pub fn on(name: &str) -> spor::RepoBranch {
    spor::RepoBranch {
        repo: PathBuf::from("/repo"),
        name: name.to_owned(),
    }
}

pub fn key() -> Secret<[u8; 32]> {
    Secret::new([7; 32])
}

/// A store in `dir` with no sync at each commit (the tests make many).
pub fn open(b: &saman::Blocking, dir: &Path, bus: &Bus) -> Store {
    Store::open(b, dir, key(), bus.clone()).expect("the store opens")
}

pub fn bus() -> Bus {
    Bus::new(straumr::Limits::default())
}

/// The folder of a stream's log, and its first segment.
pub fn seg_path(root: &Path, s: StreamId) -> PathBuf {
    root.join(format!("{:016x}", s.0)).join("events.0000.seg")
}

pub fn writer(st: &mut Store, name: &str) -> WriterId {
    st.writer(WriterSpec {
        kind: WriterKind::Person,
        name: name.into(),
        machine: "m1".into(),
    })
    .expect("a writer")
}

/// A writer that no other author of the test has: its name carries `next`, which only grows. A writer's name is its
/// identity, so an author that started again from number 0 under a used name would repeat the ids of its first events,
/// and the store would drop them as events it has already.
pub fn fresh_writer(st: &mut Store, next: &mut u64) -> WriterId {
    let name = format!("w{}", *next);
    *next += 1;
    writer(st, &name)
}

/// A writer of an editor run: what a journal may name.
pub fn editor(st: &mut Store, name: &str) -> WriterId {
    st.writer(WriterSpec {
        kind: WriterKind::Person,
        name: name.into(),
        machine: "editor".into(),
    })
    .expect("a writer")
}

pub fn take(b: &saman::Blocking, st: &mut Store, s: StreamId, evs: &[Event]) -> spor::Taken {
    st.take(b, s, evs, &Cause::default(), TakeFrom::Tool)
        .expect("a take")
}

pub fn doc_id(w: WriterId, seq: u64) -> DocId {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in w.0.iter().chain(seq.to_le_bytes().iter()) {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    DocId(h)
}

fn front_update(front: &mut Vec<EventId>, ev: &Event) {
    front.retain(|f| !ev.parents.0.contains(f));
    front.push(ev.id);
    front.sort();
}

/// One writer's view: it numbers its events, and each text event has the frontier of the document it saw as its parents.
pub struct Author {
    pub w: WriterId,
    seq: u64,
    front: BTreeMap<DocId, Vec<EventId>>,
    path_front: Vec<EventId>,
    pub task: Option<TaskId>,
    clock: u64,
}

impl Author {
    pub fn new(w: WriterId) -> Author {
        Author {
            w,
            seq: 0,
            front: BTreeMap::new(),
            path_front: Vec::new(),
            task: None,
            clock: 0,
        }
    }

    /// The next free number of this writer (so a store's `next_seq` can be compared).
    pub fn seq(&self) -> u64 {
        self.seq
    }

    fn emit(&mut self, parents: Vec<EventId>, op: Op) -> Event {
        let ev = Event {
            id: EventId {
                writer: self.w,
                seq: self.seq,
            },
            parents: Version::of(parents),
            task: self.task,
            time_ms: self.clock,
            op,
        };
        self.seq += 1;
        self.clock += 100;
        self.see(std::slice::from_ref(&ev));
        ev
    }

    /// The next event gets number `seq` (the store's next one for this writer).
    pub fn number_from(&mut self, seq: u64) {
        self.seq = seq;
    }

    /// This author has seen `evs` (its own are seen already): later events have them as parents.
    pub fn see(&mut self, evs: &[Event]) {
        for ev in evs {
            match &ev.op {
                Op::Insert { doc, .. } | Op::Delete { doc, .. } => {
                    front_update(self.front.entry(*doc).or_default(), ev);
                }
                Op::Create { .. } | Op::Rename { .. } | Op::Remove { .. } => {
                    front_update(&mut self.path_front, ev);
                }
                _ => {}
            }
        }
    }

    /// A new document at `path` with `text`: its `Create` event, and its first insert when `text` is not empty.
    pub fn create(&mut self, path: &str, text: &str) -> (DocId, Vec<Event>) {
        let doc = doc_id(self.w, self.seq);
        let parents = self.path_front.clone();
        let mut out = vec![self.emit(
            parents,
            Op::Create {
                doc,
                path: PathBuf::from(path),
                bytes: false,
            },
        )];
        if !text.is_empty() {
            out.push(self.insert(doc, 0, text));
        }
        (doc, out)
    }

    pub fn insert(&mut self, doc: DocId, pos: usize, text: &str) -> Event {
        let parents = self.front.get(&doc).cloned().unwrap_or_default();
        self.emit(
            parents,
            Op::Insert {
                doc,
                pos,
                text: text.into(),
            },
        )
    }

    /// An insert after `parents`: the document as a stream has it, whatever this author saw.
    pub fn insert_after(
        &mut self,
        doc: DocId,
        pos: usize,
        text: &str,
        parents: Vec<EventId>,
    ) -> Event {
        self.emit(
            parents,
            Op::Insert {
                doc,
                pos,
                text: text.into(),
            },
        )
    }

    pub fn delete(&mut self, doc: DocId, pos: usize, len: usize, text: &str) -> Event {
        let parents = self.front.get(&doc).cloned().unwrap_or_default();
        self.emit(
            parents,
            Op::Delete {
                doc,
                pos,
                len,
                text: text.into(),
            },
        )
    }

    pub fn rename(&mut self, from: &str, to: &str) -> Event {
        let parents = self.path_front.clone();
        self.emit(
            parents,
            Op::Rename {
                from: PathBuf::from(from),
                to: PathBuf::from(to),
            },
        )
    }
}

/// The text of the document at `path` in stream `s` now.
pub fn text_of(b: &saman::Blocking, st: &mut Store, s: StreamId, path: &str) -> String {
    let bytes = st
        .text(b, s, Path::new(path))
        .expect("a read")
        .unwrap_or_default();
    String::from_utf8(bytes).expect("UTF-8")
}

// ---- the offline-hour scene (a port of the spike's) ----

pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % n
    }
}

/// Sums of line lengths (with their newlines), for the char offset of (line, col) in O(log n).
struct Fenwick(Vec<i64>);

impl Fenwick {
    fn new(vals: &[usize]) -> Fenwick {
        let mut f = Fenwick(vec![0; vals.len() + 1]);
        for (i, &v) in vals.iter().enumerate() {
            f.add(i, v as i64);
        }
        f
    }

    fn add(&mut self, i: usize, d: i64) {
        let mut i = i + 1;
        while i < self.0.len() {
            self.0[i] += d;
            i += i & i.wrapping_neg();
        }
    }

    fn prefix(&self, i: usize) -> usize {
        let (mut i, mut s) = (i, 0);
        while i > 0 {
            s += self.0[i];
            i -= i & i.wrapping_neg();
        }
        s as usize
    }
}

const TYPED: &[u8] = b"abcdefghijklmnopqrstuvwxyz_ ();=.,";

/// Synthetic typing in a writer's own lines: 90 % a char at the cursor, 8 % a backspace, 2 % a jump to another owned line
/// first. It never types or deletes a newline, so the line numbers stay the base's.
pub struct Typist {
    pub lines: Vec<Vec<char>>,
    fen: Fenwick,
    owned: Vec<usize>,
    line: usize,
    col: usize,
    rng: Rng,
}

impl Typist {
    pub fn new(base: &[Vec<char>], owned: Vec<usize>, seed: u64) -> Typist {
        let lens: Vec<usize> = base.iter().map(|l| l.len() + 1).collect();
        let line = owned[0];
        Typist {
            lines: base.to_vec(),
            fen: Fenwick::new(&lens),
            owned,
            line,
            col: 0,
            rng: Rng::new(seed),
        }
    }

    fn pos(&self, line: usize, col: usize) -> usize {
        self.fen.prefix(line) + col
    }

    /// Inserts `s` at (line, col) in the model: the position and the text.
    pub fn insert_at(&mut self, line: usize, col: usize, s: &str) -> (usize, String) {
        let pos = self.pos(line, col);
        for (k, c) in s.chars().enumerate() {
            self.lines[line].insert(col + k, c);
        }
        self.fen.add(line, s.chars().count() as i64);
        (pos, s.to_string())
    }

    /// The next edit: `Ok((pos, text))` an insert, `Err((pos, text))` a one-char delete.
    pub fn step(&mut self) -> Result<(usize, String), (usize, String)> {
        let r = self.rng.below(100);
        if r < 2 {
            self.line = self.owned[self.rng.below(self.owned.len() as u64) as usize];
            self.col = self.rng.below(self.lines[self.line].len() as u64 + 1) as usize;
        }
        if r < 10 && self.col > 0 {
            let c = self.lines[self.line].remove(self.col - 1);
            self.fen.add(self.line, -1);
            self.col -= 1;
            return Err((self.pos(self.line, self.col), c.to_string()));
        }
        let c = TYPED[self.rng.below(TYPED.len() as u64) as usize] as char;
        let (line, col) = (self.line, self.col);
        self.col += 1;
        Ok(self.insert_at(line, col, &c.to_string()))
    }
}

pub fn base_lines(n: usize, seed: u64) -> Vec<Vec<char>> {
    let mut r = Rng::new(seed);
    (0..n)
        .map(|i| {
            let len = 20 + r.below(40) as usize;
            let mut l: Vec<char> = format!("let v{i} = ").chars().collect();
            while l.len() < len {
                l.push(TYPED[r.below(TYPED.len() as u64) as usize] as char);
            }
            l
        })
        .collect()
}

pub fn join(lines: &[Vec<char>]) -> String {
    let mut s = String::new();
    for l in lines {
        s.extend(l.iter());
        s.push('\n');
    }
    s
}

/// The single insertion that turns `base` into `side`: its column and text.
fn insertion(base: &[char], side: &[char]) -> (usize, Vec<char>) {
    let c = base.iter().zip(side).take_while(|(a, b)| a == b).count();
    let n = side.len() - base.len();
    (c, side[c..c + n].to_vec())
}

/// The merge line by line: a line one side changed takes that side's text; a line both changed (each with one insertion, at
/// different columns) gets both.
pub fn reference_merge(base: &[Vec<char>], a: &[Vec<char>], b: &[Vec<char>]) -> String {
    let mut out = Vec::with_capacity(base.len());
    for i in 0..base.len() {
        let (o, x, y) = (&base[i], &a[i], &b[i]);
        out.push(if x == o {
            y.clone()
        } else if y == o {
            x.clone()
        } else {
            let (ca, ia) = insertion(o, x);
            let (cb, ib) = insertion(o, y);
            assert_ne!(ca, cb, "the planted insertions are at different columns");
            let mut l = o.clone();
            let (first, second) = if ca > cb {
                ((ca, ia), (cb, ib))
            } else {
                ((cb, ib), (ca, ia))
            };
            l.splice(first.0..first.0, first.1);
            l.splice(second.0..second.0, second.1);
            l
        });
    }
    join(&out)
}

pub const PLANTED: [usize; 3] = [1048, 2548, 4048];

/// What the scene made: the stream with the base text and A's typing (the trunk), the stream with B's (a fork), and the text
/// the line-by-line reference gives.
pub struct Offline {
    pub trunk: StreamId,
    pub fork: StreamId,
    pub reference: String,
}

/// Two writers start from one 5,000-line document and each types `each` events with no sync, each in its own 47-line blocks (A
/// the even ones, B the odd ones; three untouched lines between). At three moments each also inserts on a planted line between
/// the blocks (A at its start, B at its end): exactly three pairs of overlapping lines. A's events go to the trunk and B's to
/// a fork of it; nothing is merged yet.
pub fn offline_hour(b: &saman::Blocking, st: &mut Store, each: usize, seed: u64) -> Offline {
    let base = base_lines(5000, seed);
    let wa = writer(st, "a");
    let wb = writer(st, "b");
    let wo = writer(st, "origin");
    let trunk = st.trunk(&on("main")).expect("a trunk");
    let mut origin = Author::new(wo);
    let (doc, evs) = origin.create("src/big.rs", &join(&base));
    take(b, st, trunk, &evs);
    let fork = st.fork(b, trunk, TaskId(1)).expect("a fork");
    let owned = |odd: usize| -> Vec<usize> {
        (0..base.len())
            .filter(|l| (l / 50) % 2 == odd && l % 50 < 47)
            .collect()
    };
    let mut ta = Typist::new(&base, owned(0), seed ^ 0xa);
    let mut tb = Typist::new(&base, owned(1), seed ^ 0xb);
    let (mut aa, mut ab) = (Author::new(wa), Author::new(wb));
    aa.see(&evs);
    ab.see(&evs);
    let marks = [each / 4, each / 2, each * 3 / 4];
    let (mut batch_a, mut batch_b) = (Vec::new(), Vec::new());
    let event = |au: &mut Author, op: Result<(usize, String), (usize, String)>| match op {
        Ok((pos, text)) => au.insert(doc, pos, &text),
        Err((pos, text)) => au.delete(doc, pos, 1, &text),
    };
    for i in 0..each {
        let (oa, ob) = match marks.iter().position(|&m| m == i) {
            Some(k) => {
                let p = PLANTED[k];
                let end = tb.lines[p].len();
                (
                    Ok(ta.insert_at(p, 0, "/*A*/")),
                    Ok(tb.insert_at(p, end, "/*B*/")),
                )
            }
            None => (ta.step(), tb.step()),
        };
        batch_a.push(event(&mut aa, oa));
        batch_b.push(event(&mut ab, ob));
        if batch_a.len() == 4000 {
            take(b, st, trunk, &batch_a);
            take(b, st, fork, &batch_b);
            batch_a.clear();
            batch_b.clear();
        }
    }
    take(b, st, trunk, &batch_a);
    take(b, st, fork, &batch_b);
    Offline {
        trunk,
        fork,
        reference: reference_merge(&base, &ta.lines, &tb.lines),
    }
}
