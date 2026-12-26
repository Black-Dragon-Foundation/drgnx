//! The merge state on the old sum tree, kept for the tests only (`same.rs` compares the two).
//!
//!
//! A run is a stretch of chars made by one insert (or one piece of it, or a piece of the start text). Each char has a
//! merge-local id (`Cid`): char `i` of the start text is `Cid(i)` (a placeholder range, never read char by char: the
//! start text is one run of 2^32 chars), and the char of the local version `lv` is `Cid(2^32 + lv)`. So every char has
//! a unique id, with a total order, also the chars of the start text.
//!
//! Each run has two flags: `prep`, the state in the prepare version (`NotYet`, `Ins`, or `Del(k)`: deleted by k events
//! of that version), and `eff`, whether the char is in the text of the effect version (inserted, and never deleted by an
//! applied event). The summary of a subtree is `(prep chars, eff chars, largest order key)`, so a position in either
//! space, or an order key, is found in O(log n).
//!
//! The id index (`ids`) is the paper's section 3.4: a persistent `Arc` tree has no stable leaf handle, so each run has a
//! dense order key (increasing in document order), and `ids` maps the first `Cid` of each run to its length and key.
//! A char is found by its id (floor entry), then its key (a seek on the largest-key dimension). A new run takes a key
//! between its neighbours, `step = min(gap / 2, 2^20)` away from the neighbour that was typed later (the larger `Cid`):
//! `left + step` when the left one is the newer (typing forward), `right - step` when the right one is (typing backward,
//! at the start of the text or after a char). So one-char typing in either direction never halves one gap again and
//! again: the gap to the older neighbour stays. The keys are in `[0, 2^63]` (the start text's run is at `2^62`); `u64::MAX`
//! is the end of the document. When two neighbours have no gap, all the keys are spread again over that range
//! (`respread`): a fallback, and it runs between ops, never while a placement scan holds a point.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use vefr::sum_tree::{Bias, ContextLessSummary, Dimension, Item, SeekTarget, SumTree};

use super::graph::Tie;

/// A merge-local char id.
pub(crate) type Cid = u64;

/// Pieces of chars as `(first id, length)`.
pub(crate) type Pieces = Vec<(Cid, u64)>;

/// Spans of the effect text as `(position, length)`.
pub(crate) type Spans = Vec<(u64, u64)>;

/// The chars of the start text are `Cid(0)` up to this; the char of `lv` is `Cid(BASE_SPAN + lv)`.
pub(crate) const BASE_SPAN: u64 = 1 << 32;

/// The largest step of a new key from its neighbour.
pub(crate) const STEP: u64 = 1 << 20;
/// Larger than any run's key: the end of the document.
const END: u64 = u64::MAX;
/// The keys of a respread are in `[0, KEY_TOP]`.
const KEY_TOP: u64 = 1 << 63;
/// The key of the start text's run.
const BASE_KEY: u64 = 1 << 62;

/// A char's state in the prepare version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Prep {
    NotYet,
    Ins,
    /// Deleted by this many events of the prepare version (1 or more).
    Del(u16),
}

#[derive(Clone, Debug)]
pub(crate) struct Run {
    pub first: Cid,
    pub len: u64,
    /// The char before the first char when it was typed (none: the start of the document).
    pub origin_left: Option<Cid>,
    /// The first char after it, at that time, that was in the document (none: the end). All chars of the run share it.
    pub origin_right: Option<Cid>,
    pub prep: Prep,
    pub eff: bool,
    /// The order key: 0 means "not given yet" (a new run before `finish`).
    pub key: u64,
}

impl Run {
    pub fn last(&self) -> Cid {
        self.first + self.len - 1
    }

    /// Cuts this run at char `at` (0 < at < len): this keeps the first part, and the rest is returned with no key. The
    /// origin_left of the rest is the last char of the first part, and both keep the origin_right.
    fn split_off(&mut self, at: u64) -> Run {
        let rest = Run {
            first: self.first + at,
            len: self.len - at,
            origin_left: Some(self.first + at - 1),
            origin_right: self.origin_right,
            prep: self.prep,
            eff: self.eff,
            key: 0,
        };
        self.len = at;
        rest
    }

    fn eff_len(&self) -> u64 {
        if self.eff { self.len } else { 0 }
    }
}

/// Cuts a run into `[0, off)`, `[off, off + take)` and `[off + take, len)`. The first piece that exists keeps the key.
fn cut(run: Run, off: u64, take: u64) -> (Option<Run>, Run, Option<Run>) {
    let mut head = run;
    let post = (off + take < head.len).then(|| head.split_off(off + take));
    if off > 0 {
        let mid = head.split_off(off);
        (Some(head), mid, post)
    } else {
        (None, head, post)
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct RunSummary {
    prep: u64,
    eff: u64,
    key: u64,
}

impl ContextLessSummary for RunSummary {
    fn zero() -> Self {
        RunSummary::default()
    }

    fn add_summary(&mut self, other: &Self) {
        self.prep += other.prep;
        self.eff += other.eff;
        self.key = self.key.max(other.key);
    }
}

impl Item for Run {
    type Summary = RunSummary;

    fn summary(&self, (): ()) -> RunSummary {
        RunSummary {
            prep: if self.prep == Prep::Ins { self.len } else { 0 },
            eff: self.eff_len(),
            key: self.key,
        }
    }
}

/// What a cursor has passed: prep chars, eff chars, and the largest key.
#[derive(Clone, Debug, Default)]
pub(crate) struct Dim {
    prep: u64,
    eff: u64,
    key: u64,
}

impl<'a> Dimension<'a, RunSummary> for Dim {
    fn zero((): ()) -> Self {
        Dim::default()
    }

    fn add_summary(&mut self, s: &'a RunSummary, (): ()) {
        self.prep += s.prep;
        self.eff += s.eff;
        self.key = self.key.max(s.key);
    }
}

/// Seek to a position in the prepare space.
struct ByPrep(u64);
/// Seek to an order key.
struct ByKey(u64);

impl<'a> SeekTarget<'a, RunSummary, Dim> for ByPrep {
    fn cmp(&self, at: &Dim, (): ()) -> Ordering {
        self.0.cmp(&at.prep)
    }
}

impl<'a> SeekTarget<'a, RunSummary, Dim> for ByKey {
    fn cmp(&self, at: &Dim, (): ()) -> Ordering {
        self.0.cmp(&at.key)
    }
}

fn beyond() -> villa::Error {
    villa::Error::invalid("a position is beyond the text")
}

fn broken(what: &str) -> villa::Error {
    villa::Error::internal(format!("the merge state is inconsistent: {what}"))
}

/// The state of one merge. A local value of one `transform` or `locate` call.
pub(crate) struct State {
    tree: SumTree<Run>,
    ids: BTreeMap<Cid, (u64, u64)>,
    /// How often all the keys were spread again (a counter for the tests).
    pub respreads: u64,
    /// The largest step of a new key from its neighbour (`STEP`; a test may make it small).
    cap: u64,
    /// One more than the largest char of the start text that an op named (the char an insert goes after, or a char a
    /// delete removed). The start text is a placeholder longer than the real one, so the caller checks this against
    /// the real length: an op that names a char at or past it was at a position beyond the text.
    base_end: u64,
}

/// Gives keys to the new runs of `items` (key 0), between their neighbours: `left` is the run before `items`, and
/// `right` the key and first char of the run after (none: the end of the document, key `END`). Returns true when two
/// neighbours have no gap: the new run then has the key of its left neighbour for now, and the caller must respread.
///
/// The new key is `step` away from the neighbour that was typed later (the one with the larger `Cid`), and so the gap
/// to the older neighbour stays large: typing forward, the left neighbour is the newer one, and typing backward at one
/// place, the right one is. A run with no left neighbour sits `step` before its right neighbour.
fn fill_keys(items: &mut [Run], left: Option<&Run>, right: Option<(u64, Cid)>, cap: u64) -> bool {
    let right_key = right.map_or(END, |r| r.0);
    let mut full = false;
    let mut prev: Option<(u64, Cid)> = left.map(|r| (r.key, r.last()));
    for i in 0..items.len() {
        if items[i].key == 0 {
            let lo = prev.map_or(0, |p| p.0);
            let hi = items[i + 1..]
                .iter()
                .find(|r| r.key != 0)
                .map_or(right_key, |r| r.key);
            let gap = hi.saturating_sub(lo);
            if gap < 2 {
                items[i].key = lo.max(1);
                full = true;
            } else {
                let next = items.get(i + 1).map(|r| r.first).or(right.map(|r| r.1));
                items[i].key = match (prev, next) {
                    // the only run: the middle, with room for typing in both directions
                    (None, None) => lo + gap / 2,
                    (Some(p), Some(n)) if n > p.1 => hi - (gap / 2).min(cap),
                    (None, Some(_)) => hi - (gap / 2).min(cap),
                    _ => lo + (gap / 2).min(cap),
                };
            }
        }
        prev = Some((items[i].key, items[i].last()));
    }
    full
}

impl State {
    /// A state that starts with the start text: one run of `BASE_SPAN` chars. With `base` false (the start of time) the
    /// text is empty and has no run.
    pub fn new(base: bool, cap: u64) -> State {
        let mut s = State {
            tree: SumTree::new(()),
            ids: BTreeMap::new(),
            respreads: 0,
            cap: cap.clamp(1, STEP),
            base_end: 0,
        };
        if base {
            let run = Run {
                first: 0,
                len: BASE_SPAN,
                origin_left: None,
                origin_right: None,
                prep: Prep::Ins,
                eff: true,
                key: BASE_KEY,
            };
            s.ids.insert(0, (run.len, run.key));
            s.tree.push(run, ());
        }
        s
    }

    pub(super) fn prep_len(&self) -> u64 {
        self.tree.summary().prep
    }

    /// The length of the effect text.
    pub fn eff_len(&self) -> u64 {
        self.tree.summary().eff
    }

    /// See `base_end`.
    pub fn base_end(&self) -> u64 {
        self.base_end
    }

    /// The order of a char: its run's key, then its offset in the run.
    fn order(&self, cid: Cid) -> (u64, u64) {
        match self.ids.range(..=cid).next_back() {
            Some((first, (_, key))) => (*key, cid - first),
            None => (0, 0),
        }
    }

    /// The order of an `origin_left`: none is before every char.
    fn order_left(&self, c: Option<Cid>) -> (u64, u64) {
        c.map_or((0, 0), |c| self.order(c))
    }

    /// The order of an `origin_right`: none is after every char.
    fn order_right(&self, c: Option<Cid>) -> (u64, u64) {
        c.map_or((END, 0), |c| self.order(c))
    }

    /// Writes the new `items` between `prefix` and `suffix`, gives the new runs their keys, and keeps the index.
    fn finish(
        &mut self,
        prefix: SumTree<Run>,
        mut items: Vec<Run>,
        suffix: SumTree<Run>,
        right: Option<(u64, Cid)>,
    ) {
        let full = fill_keys(&mut items, prefix.last(), right, self.cap);
        for r in &items {
            self.ids.insert(r.first, (r.len, r.key));
        }
        let mut tree = prefix;
        tree.extend(items, ());
        tree.append(suffix, ());
        self.tree = tree;
        if full {
            self.respread();
        }
    }

    /// Spreads all the keys again over `[0, KEY_TOP]`, in order.
    fn respread(&mut self) {
        let mut runs: Vec<Run> = self.tree.iter().cloned().collect();
        let step = KEY_TOP / (runs.len() as u64 + 1);
        self.ids.clear();
        for (i, r) in runs.iter_mut().enumerate() {
            r.key = step * (i as u64 + 1);
            self.ids.insert(r.first, (r.len, r.key));
        }
        self.tree = SumTree::from_iter(runs, ());
        self.respreads += 1;
    }

    /// The paper's YjsMod: where the new run goes among the runs `scan` that stand between its `origin_left` `l` and
    /// its `origin_right` `r` (all of them concurrent with it). Returns the index in `scan` to insert before. The runs
    /// are read by the origins of their first char.
    /// - Different origin_left: if it is before `l`, stop (the run hangs off an earlier char: the new run goes before it);
    ///   else go on.
    /// - Same origin_left and same origin_right: the smaller `(writer, seq)` goes first. If the new run is smaller, stop;
    ///   else it goes after this one (`scanning` is off).
    /// - Same origin_left and a different origin_right: if the other's origin_right is before `r`, turn `scanning` on
    ///   and save this point (the new run may have to go before the runs we pass); else turn it off.
    ///
    /// At the end the point is the saved one if `scanning` is on, else where the scan stopped.
    fn place(
        &self,
        scan: &[Run],
        l: Option<Cid>,
        r: Option<Cid>,
        me: Tie,
        tie: &dyn Fn(Cid) -> Tie,
    ) -> usize {
        let lp = self.order_left(l);
        let rp = self.order_right(r);
        let mut scanning = false;
        let mut saved = 0;
        let mut dest = scan.len();
        for (i, o) in scan.iter().enumerate() {
            if o.origin_left == l {
                if o.origin_right == r {
                    if me < tie(o.first) {
                        dest = i;
                        break;
                    }
                    scanning = false;
                } else if self.order_right(o.origin_right) < rp {
                    if !scanning {
                        scanning = true;
                        saved = i;
                    }
                } else {
                    scanning = false;
                }
            } else if self.order_left(o.origin_left) < lp {
                dest = i;
                break;
            }
        }
        if scanning { saved } else { dest }
    }

    /// Inserts a run of `len` chars with ids from `first` at prepare position `p`. Returns the position of the run in the
    /// effect text. The run's `origin_left` is the char before `p` (in the prepare version), its `origin_right` the first
    /// char after that is not `NotYet`; the runs between (all `NotYet`) were typed concurrently, and `place` orders the
    /// new run among them.
    pub fn insert(
        &mut self,
        p: u64,
        first: Cid,
        len: u64,
        tie: &dyn Fn(Cid) -> Tie,
    ) -> villa::Result<u64> {
        if p > self.prep_len() {
            return Err(beyond());
        }
        let mut cur = self.tree.cursor::<Dim>(());
        let (prefix, l, mut win) = if p == 0 {
            (cur.slice(&ByPrep(0), Bias::Left), None, Vec::new())
        } else {
            let prefix = cur.slice(&ByPrep(p - 1), Bias::Right);
            let run = cur
                .item()
                .ok_or_else(|| broken("no run holds the char before the position"))?
                .clone();
            let off = p - 1 - cur.start().prep;
            let l = run.first + off;
            let mut win = Vec::new();
            if off + 1 < run.len {
                let mut head = run;
                let rest = head.split_off(off + 1);
                win.push(head);
                win.push(rest);
            } else {
                win.push(run);
            }
            cur.next();
            (prefix, Some(l), win)
        };
        let split = win.len() == 2;
        let mut scan: Vec<Run> = Vec::new();
        if !split {
            while let Some(it) = cur.item() {
                if it.prep != Prep::NotYet {
                    break;
                }
                scan.push(it.clone());
                cur.next();
            }
        }
        let r = if split {
            Some(win[1].first)
        } else {
            cur.item().map(|it| it.first)
        };
        let right = cur.item().map(|it| (it.key, it.first));
        let suffix = cur.suffix();
        let me = tie(first);
        let d = self.place(&scan, l, r, me, tie);
        // the new run goes after the piece that holds `l` (the first of `win`), and after the `d` runs of the scan
        let at = usize::from(p > 0) + d;
        win.extend(scan);
        win.insert(
            at,
            Run {
                first,
                len,
                origin_left: l,
                origin_right: r,
                prep: Prep::Ins,
                eff: true,
                key: 0,
            },
        );
        let eff_pos = prefix.summary().eff + win[..at].iter().map(Run::eff_len).sum::<u64>();
        drop(cur);
        if let Some(l) = l.filter(|l| *l < BASE_SPAN) {
            self.base_end = self.base_end.max(l + 1);
        }
        self.finish(prefix, win, suffix, right);
        Ok(eff_pos)
    }

    /// Deletes `n` chars from prepare position `p`: each char that is `Ins` in the prepare version becomes `Del(1)`.
    /// Returns the pieces it deleted (the delete's targets, as ids) and the deletes in the effect text, as `(pos, len)`
    /// in the order to apply them (a char that an applied event deleted before gives none).
    pub fn delete(&mut self, p: u64, n: u64) -> villa::Result<(Pieces, Spans)> {
        if p.checked_add(n).is_none_or(|end| end > self.prep_len()) {
            return Err(beyond());
        }
        let mut cur = self.tree.cursor::<Dim>(());
        let prefix = cur.slice(&ByPrep(p), Bias::Right);
        let mut first_off = p - cur.start().prep;
        let mut eff_pos = cur.start().eff;
        let mut remaining = n;
        let mut win = Vec::new();
        let mut targets = Vec::new();
        let mut out: Vec<(u64, u64)> = Vec::new();
        while remaining > 0 {
            let run = cur
                .item()
                .ok_or_else(|| broken("a delete runs past the end"))?
                .clone();
            cur.next();
            if run.prep != Prep::Ins {
                eff_pos += run.eff_len();
                win.push(run);
                continue;
            }
            let off = std::mem::take(&mut first_off);
            let take = remaining.min(run.len - off);
            let (pre, mut mid, post) = cut(run, off, take);
            if let Some(pre) = pre {
                eff_pos += pre.eff_len();
                win.push(pre);
            }
            targets.push((mid.first, mid.len));
            mid.prep = Prep::Del(1);
            if mid.eff {
                match out.last_mut() {
                    Some(last) if last.0 == eff_pos => last.1 += mid.len,
                    _ => out.push((eff_pos, mid.len)),
                }
                mid.eff = false;
            }
            win.push(mid);
            win.extend(post);
            remaining -= take;
        }
        let right = cur.item().map(|it| (it.key, it.first));
        let suffix = cur.suffix();
        drop(cur);
        for (c, l) in &targets {
            if *c < BASE_SPAN {
                self.base_end = self.base_end.max(c + l);
            }
        }
        self.finish(prefix, win, suffix, right);
        Ok((targets, out))
    }

    /// Changes the `prep` state of the chars `[c, c + len)` with `f` (a retreat or an advance of one event). The range
    /// is a union of whole runs, but a run is cut when it is not.
    pub fn update(
        &mut self,
        mut c: Cid,
        len: u64,
        f: &dyn Fn(Prep) -> villa::Result<Prep>,
    ) -> villa::Result<()> {
        let end = c + len;
        while c < end {
            let (first, plen, key) = match self.ids.range(..=c).next_back() {
                Some((first, (plen, key))) if c < first + plen => (*first, *plen, *key),
                _ => return Err(broken("a char is not in the index")),
            };
            let chunk_end = end.min(first + plen);
            let mut cur = self.tree.cursor::<Dim>(());
            let prefix = cur.slice(&ByKey(key), Bias::Left);
            let run = cur
                .item()
                .ok_or_else(|| broken("no run has the key of its index entry"))?
                .clone();
            if run.first != first {
                return Err(broken("the run of a key is not the run of its index entry"));
            }
            cur.next();
            let right = cur.item().map(|it| (it.key, it.first));
            let suffix = cur.suffix();
            drop(cur);
            let (pre, mut mid, post) = cut(run, c - first, chunk_end - c);
            mid.prep = f(mid.prep)?;
            let mut items = Vec::with_capacity(3);
            items.extend(pre);
            items.push(mid);
            items.extend(post);
            self.finish(prefix, items, suffix, right);
            c = chunk_end;
        }
        Ok(())
    }

    /// Where a char is in the effect text: `Some((true, pos))` when it is there, `Some((false, pos))` when it was
    /// deleted (`pos` is where it stood), `None` when the merge never saw it.
    pub fn locate(&self, cid: Cid) -> Option<(bool, u64)> {
        let (first, key) = match self.ids.range(..=cid).next_back() {
            Some((first, (plen, key))) if cid < first + plen => (*first, *key),
            _ => return None,
        };
        let mut cur = self.tree.cursor::<Dim>(());
        cur.seek(&ByKey(key), Bias::Left);
        let run = cur.item()?;
        if run.first != first {
            return None;
        }
        let before = cur.start().eff;
        Some(if run.eff {
            (true, before + (cid - first))
        } else {
            (false, before)
        })
    }
}
