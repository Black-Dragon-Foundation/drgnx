//! The text tree: a B+ tree whose nodes are shared between copies, so a copy of the text costs one counter. A leaf holds
//! entries: a page of typed text with a fixed size, or a range of the mapped file. Each node holds the bytes, chars and
//! lines of its children in three flat arrays.
//!
//! test-pattern: property (P). The model is a plain list of bytes. Files are written in the sandbox's temp HOME.

use std::ops::{AddAssign, Range};
use std::sync::Arc;

use crate::original::Original;

/// The most children of a node.
pub(crate) const FAN: usize = 16;
/// A node with fewer children than this joins its neighbour.
const MIN_FAN: usize = FAN / 2;
/// The largest page.
pub(crate) const PAGE: usize = 2048;
/// A page with less text than this, beside another page, joins it.
const MIN_PAGE: usize = PAGE / 2;
/// The most text of a page that is loaded: the rest is room to grow.
const LOAD: usize = PAGE - PAGE / 16;
/// The smallest allocation of a page. The sizes are this one, doubled up to [`PAGE`].
const SMALL_PAGE: usize = 256;
/// A piece of the mapped file that is smaller than this is copied into a page.
const MIN_MAPPED: usize = 1024;

/// The bytes, chars and lines of a part of the text. A char is a lead byte; a line is a newline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Sum {
    pub bytes: usize,
    pub chars: usize,
    pub lines: usize,
}

fn is_lead(b: u8) -> bool {
    (b as i8) >= -0x40
}

impl Sum {
    pub(crate) fn of(text: &[u8]) -> Sum {
        Sum {
            bytes: text.len(),
            chars: text.iter().filter(|&&b| is_lead(b)).count(),
            lines: memchr::memchr_iter(b'\n', text).count(),
        }
    }
}

impl AddAssign for Sum {
    fn add_assign(&mut self, o: Sum) {
        self.bytes += o.bytes;
        self.chars += o.chars;
        self.lines += o.lines;
    }
}

/// One entry of a leaf. Its length is in the leaf's array of bytes.
#[derive(Clone, Debug)]
pub(crate) enum Entry {
    /// A range of the mapped original, from this offset.
    Mapped(u64),
    /// Typed text. The allocation has a fixed size; the used part is the entry's length.
    Page(Arc<[u8]>),
}

thread_local! {
    /// How many entries this thread has read (the tests' measure of the work that a key press does).
    static READS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many pieces of a text (a page, or a part of a mapped file) this thread has read so far.
pub fn reads() -> u64 {
    READS.with(std::cell::Cell::get)
}

impl Entry {
    /// The `len` bytes of the entry.
    ///
    /// # Panics
    /// A mapped entry without its original.
    pub(crate) fn bytes<'a>(&'a self, len: usize, orig: Option<&'a Original>) -> &'a [u8] {
        READS.with(|n| n.set(n.get() + 1));
        match self {
            Entry::Mapped(off) => orig
                .expect("a mapped entry needs its original")
                .slice_unchecked(*off as usize..*off as usize + len),
            Entry::Page(p) => &p[..len],
        }
    }
}

/// An entry with its sums.
#[derive(Clone, Debug)]
pub(crate) struct Item {
    pub sum: Sum,
    pub entry: Entry,
}

/// A page for `text` (no more than [`PAGE`] bytes).
fn page(text: &[u8]) -> Arc<[u8]> {
    let size = text.len().next_power_of_two().max(SMALL_PAGE);
    let mut page: Arc<[u8]> = std::iter::repeat_n(0, size).collect();
    Arc::make_mut(&mut page)[..text.len()].copy_from_slice(text);
    page
}

fn page_item(text: &[u8]) -> Item {
    Item {
        sum: Sum::of(text),
        entry: Entry::Page(page(text)),
    }
}

/// `text` in parts of near equal size, no more than `max` bytes each, cut between chars.
fn cut(mut text: &[u8], max: usize) -> Vec<&[u8]> {
    let mut out = Vec::new();
    while !text.is_empty() {
        let even = text.len().div_ceil(text.len().div_ceil(max));
        let mut at = even;
        while at < text.len() && !is_lead(text[at]) && even - at < 3 {
            at -= 1;
        }
        // more than 3 continuation bytes are no char: they are cut where the size says
        if at < text.len() && !is_lead(text[at]) {
            at = even;
        }
        let (head, rest) = text.split_at(at);
        out.push(head);
        text = rest;
    }
    out
}

/// Text that is loaded, or typed into an empty tree, as pages. Pages of a long text keep room to grow, so that the
/// first edit does not cut them. One thread makes all the pages: glibc gives a freed block back only to the arena that
/// made it, and the pages of many worker threads are then lost to the thread that edits.
pub(crate) fn pages(text: &[u8]) -> Vec<Item> {
    use rayon::prelude::*;
    let parts = cut(text, if text.len() <= PAGE { PAGE } else { LOAD });
    let sums: Vec<Sum> = parts.par_iter().map(|p| Sum::of(p)).collect();
    parts
        .into_iter()
        .zip(sums)
        .map(|(part, sum)| Item {
            sum,
            entry: Entry::Page(page(part)),
        })
        .collect()
}

/// A node: the sums of its children in three flat arrays, and the children. All leaves have one depth.
#[derive(Clone)]
struct Node {
    bytes: Vec<usize>,
    chars: Vec<usize>,
    lines: Vec<usize>,
    kids: Kids,
}

#[derive(Clone)]
enum Kids {
    Leaf(Vec<Entry>),
    Inner(Vec<Arc<Node>>),
}

/// A piece of an edited leaf, before it becomes entries.
enum Part {
    Mapped(u64, usize),
    Text(Vec<u8>),
}

fn type_in(parts: &mut Vec<Part>, text: &[u8]) {
    match parts.last_mut() {
        Some(Part::Text(t)) => t.extend_from_slice(text),
        _ => parts.push(Part::Text(text.to_vec())),
    }
}

/// What stays of an entry: the bytes `range` of its `len`.
fn keep(
    parts: &mut Vec<Part>,
    entry: &Entry,
    len: usize,
    range: Range<usize>,
    orig: Option<&Original>,
) {
    if range.is_empty() {
        return;
    }
    match entry {
        Entry::Mapped(off) if range.len() >= MIN_MAPPED => {
            parts.push(Part::Mapped(*off + range.start as u64, range.len()));
        }
        _ => type_in(parts, &entry.bytes(len, orig)[range]),
    }
}

fn is_page(entries: &[Entry], k: usize) -> bool {
    matches!(entries.get(k), Some(Entry::Page(_)))
}

impl Default for Node {
    fn default() -> Node {
        Node::empty(Kids::Leaf(Vec::new()))
    }
}

impl Node {
    fn empty(kids: Kids) -> Node {
        Node {
            bytes: Vec::new(),
            chars: Vec::new(),
            lines: Vec::new(),
            kids,
        }
    }

    fn len(&self) -> usize {
        self.bytes.len()
    }

    fn sum(&self, k: usize) -> Sum {
        Sum {
            bytes: self.bytes[k],
            chars: self.chars[k],
            lines: self.lines[k],
        }
    }

    fn total(&self) -> Sum {
        Sum {
            bytes: self.bytes.iter().sum(),
            chars: self.chars.iter().sum(),
            lines: self.lines.iter().sum(),
        }
    }

    fn set(&mut self, k: usize, sum: Sum) {
        self.bytes[k] = sum.bytes;
        self.chars[k] = sum.chars;
        self.lines[k] = sum.lines;
    }

    fn splice_sums(&mut self, at: Range<usize>, sums: &[Sum]) {
        self.bytes.splice(at.clone(), sums.iter().map(|s| s.bytes));
        self.chars.splice(at.clone(), sums.iter().map(|s| s.chars));
        self.lines.splice(at, sums.iter().map(|s| s.lines));
    }

    fn replace_entries(&mut self, at: Range<usize>, items: Vec<Item>) {
        let sums: Vec<Sum> = items.iter().map(|i| i.sum).collect();
        self.splice_sums(at.clone(), &sums);
        if let Kids::Leaf(entries) = &mut self.kids {
            entries.splice(at, items.into_iter().map(|i| i.entry));
        }
    }

    fn replace_kids(&mut self, at: Range<usize>, nodes: Vec<Node>) {
        let sums: Vec<Sum> = nodes.iter().map(Node::total).collect();
        self.splice_sums(at.clone(), &sums);
        if let Kids::Inner(kids) = &mut self.kids {
            kids.splice(at, nodes.into_iter().map(Arc::new));
        }
    }

    fn split_off(&mut self, from: usize) -> Node {
        Node {
            bytes: self.bytes.split_off(from),
            chars: self.chars.split_off(from),
            lines: self.lines.split_off(from),
            kids: match &mut self.kids {
                Kids::Leaf(e) => Kids::Leaf(e.split_off(from)),
                Kids::Inner(k) => Kids::Inner(k.split_off(from)),
            },
        }
    }

    /// Cuts a node with too many children into nodes of near equal size.
    fn split(mut self) -> Vec<Node> {
        let groups = self.len().div_ceil(FAN);
        let mut out: Vec<Node> = (1..=groups)
            .rev()
            .map(|left| self.split_off(self.len() - self.len() / left))
            .collect();
        out.reverse();
        out
    }

    /// Puts the children of `right`, a node of the same height, after these.
    fn append(&mut self, right: Node) {
        self.bytes.extend(right.bytes);
        self.chars.extend(right.chars);
        self.lines.extend(right.lines);
        match (&mut self.kids, right.kids) {
            (Kids::Leaf(a), Kids::Leaf(b)) => a.extend(b),
            (Kids::Inner(a), Kids::Inner(b)) => a.extend(b),
            _ => unreachable!("neighbours have one height"),
        }
    }

    /// The first child that ends at or after byte `off`, and where it starts.
    fn at(&self, off: usize) -> (usize, usize) {
        let mut start = 0;
        for (k, &len) in self.bytes.iter().enumerate() {
            if start + len >= off || k + 1 == self.len() {
                return (k, start);
            }
            start += len;
        }
        (0, 0)
    }

    /// Replaces the bytes of `range` with `text`. The node can then have any number of children: its parent corrects it.
    fn splice(&mut self, range: Range<usize>, text: &[u8], orig: Option<&Original>) {
        let (i, si) = self.at(range.start);
        let (j, sj) = self.at(range.end);
        let Kids::Inner(kids) = &mut self.kids else {
            self.splice_leaf((i, si), (j, sj), range, text, orig);
            return;
        };
        if i == j {
            let kid = Arc::make_mut(&mut kids[i]);
            kid.splice(range.start - si..range.end - si, text, orig);
            let sum = kid.total();
            self.set(i, sum);
        } else {
            let first = Arc::make_mut(&mut kids[i]);
            first.splice(range.start - si..self.bytes[i], text, orig);
            let a = first.total();
            let last = Arc::make_mut(&mut kids[j]);
            last.splice(0..range.end - sj, &[], orig);
            let b = last.total();
            self.set(i, a);
            self.set(j, b);
            self.replace_kids(i + 1..j, Vec::new());
        }
        self.balance(i, i + 2);
    }

    fn splice_leaf(
        &mut self,
        (i, si): (usize, usize),
        (j, sj): (usize, usize),
        range: Range<usize>,
        text: &[u8],
        orig: Option<&Original>,
    ) {
        let Kids::Leaf(entries) = &mut self.kids else {
            return;
        };
        if entries.is_empty() {
            self.replace_entries(0..0, pages(text));
            return;
        }
        if i == j {
            // the edit of one page that stays one page: in place, or in a copy when a copy of the text holds the page
            let len = self.bytes[i];
            let (a, del) = (range.start - si, range.len());
            let new = len - del + text.len();
            let alone =
                !i.checked_sub(1).is_some_and(|k| is_page(entries, k)) && !is_page(entries, i + 1);
            if new > 0
                && new <= PAGE
                && (new >= MIN_PAGE || new >= len || alone)
                && let Entry::Page(buf) = &mut entries[i]
            {
                if new > buf.len() || (buf.len() > SMALL_PAGE && new * 4 < buf.len()) {
                    *buf = page(&[&buf[..a], text, &buf[a + del..len]].concat());
                } else {
                    let b = Arc::make_mut(buf);
                    b.copy_within(a + del..len, a + text.len());
                    b[a..a + text.len()].copy_from_slice(text);
                }
                let sum = Sum::of(&buf[..new]);
                self.set(i, sum);
                return;
            }
        }
        let mut parts = Vec::new();
        keep(
            &mut parts,
            &entries[i],
            self.bytes[i],
            0..range.start - si,
            orig,
        );
        type_in(&mut parts, text);
        keep(
            &mut parts,
            &entries[j],
            self.bytes[j],
            range.end - sj..self.bytes[j],
            orig,
        );
        // A full page gives text to a neighbour before it becomes more pages, and a small one joins a neighbour.
        let (mut lo, mut hi) = (i, j + 1);
        let count = parts.len();
        for (k, part) in parts.iter_mut().enumerate() {
            let Part::Text(t) = part else {
                continue;
            };
            let mut took = false;
            while t.len() < MIN_PAGE || (t.len() > PAGE && !took) {
                let left =
                    (k == 0 && lo > 0 && is_page(entries, lo - 1)).then(|| self.bytes[lo - 1]);
                let right = (k + 1 == count && is_page(entries, hi)).then(|| self.bytes[hi]);
                let from_left = match (left, right) {
                    (Some(l), Some(r)) => l <= r,
                    (Some(_), None) => true,
                    (None, Some(_)) => false,
                    (None, None) => break,
                };
                if from_left {
                    lo -= 1;
                    t.splice(
                        0..0,
                        entries[lo].bytes(self.bytes[lo], orig).iter().copied(),
                    );
                } else {
                    t.extend_from_slice(entries[hi].bytes(self.bytes[hi], orig));
                    hi += 1;
                }
                took = true;
            }
        }
        let mut items = Vec::new();
        for part in parts {
            match part {
                Part::Mapped(off, len) => {
                    let entry = Entry::Mapped(off);
                    let sum = Sum::of(entry.bytes(len, orig));
                    items.push(Item { sum, entry });
                }
                Part::Text(t) => items.extend(cut(&t, PAGE).into_iter().map(page_item)),
            }
        }
        self.replace_entries(lo..hi, items);
    }

    /// Drops, cuts and joins the children `from..to` after an edit, so that each has a size in its bounds.
    fn balance(&mut self, from: usize, mut to: usize) {
        let mut k = from;
        loop {
            let Kids::Inner(kids) = &mut self.kids else {
                return;
            };
            if k >= to.min(kids.len()) {
                return;
            }
            let n = kids[k].len();
            if n == 0 {
                self.replace_kids(k..k + 1, Vec::new());
                to -= 1;
            } else if n > FAN {
                let parts = std::mem::take(Arc::make_mut(&mut kids[k])).split();
                let made = parts.len();
                self.replace_kids(k..k + 1, parts);
                k += made;
                to += made - 1;
            } else if n < MIN_FAN && kids.len() > 1 {
                let a = if k + 1 < kids.len() { k } else { k - 1 };
                let mut both = std::mem::take(Arc::make_mut(&mut kids[a]));
                both.append(std::mem::take(Arc::make_mut(&mut kids[a + 1])));
                self.replace_kids(a..a + 2, vec![both]);
                if a + 1 < to {
                    to -= 1;
                }
                k = a;
            } else {
                k += 1;
            }
        }
    }

    #[cfg(test)]
    fn audit(&self, orig: Option<&Original>, root: bool) -> Result<usize, String> {
        if self.len() > FAN || (self.len() == 0 && !root) {
            return Err(format!("a node with {} children", self.len()));
        }
        match &self.kids {
            Kids::Leaf(entries) => {
                for (k, e) in entries.iter().enumerate() {
                    let len = self.bytes[k];
                    if len == 0 {
                        return Err("an empty entry".into());
                    }
                    if let Entry::Page(p) = e
                        && (len > p.len() || p.len() > PAGE)
                    {
                        return Err(format!("{len} bytes in a page of {}", p.len()));
                    }
                    if Sum::of(e.bytes(len, orig)) != self.sum(k) {
                        return Err(format!("the sums of entry {k} are wrong"));
                    }
                }
                Ok(1)
            }
            Kids::Inner(kids) => {
                let mut depth = None;
                for (k, kid) in kids.iter().enumerate() {
                    if kid.total() != self.sum(k) {
                        return Err(format!("the sums of child {k} are wrong"));
                    }
                    let d = kid.audit(orig, false)?;
                    if depth.replace(d).is_some_and(|had| had != d) {
                        return Err("leaves at two depths".into());
                    }
                }
                Ok(depth.unwrap_or(0) + 1)
            }
        }
    }
}

/// An entry that a search found, with the sums of all text before it.
#[derive(Clone, Copy)]
pub(crate) struct Found<'a> {
    pub before: Sum,
    pub sum: Sum,
    pub entry: &'a Entry,
}

impl<'a> Found<'a> {
    pub(crate) fn bytes(&self, orig: Option<&'a Original>) -> &'a [u8] {
        self.entry.bytes(self.sum.bytes, orig)
    }
}

/// What a search counts.
#[derive(Clone, Copy, Debug)]
pub(crate) enum By {
    Bytes,
    Chars,
    /// The entry that holds the newline with this number (from 1).
    Lines,
}

#[derive(Clone, Default)]
pub(crate) struct Tree {
    root: Arc<Node>,
}

impl Tree {
    pub(crate) fn from_items(items: Vec<Item>) -> Tree {
        let mut root = Node::default();
        root.replace_entries(0..0, items);
        root.grow();
        Tree {
            root: Arc::new(root),
        }
    }

    pub(crate) fn total(&self) -> Sum {
        self.root.total()
    }

    /// All entries, for a new build.
    pub(crate) fn items(&self) -> Vec<Item> {
        self.iter_from(0)
            .map(|f| Item {
                sum: f.sum,
                entry: f.entry.clone(),
            })
            .collect()
    }

    /// Replaces the bytes of `range` with `text`. Nodes and pages that a copy of the tree holds are copied first.
    pub(crate) fn replace(&mut self, range: Range<usize>, text: &[u8], orig: Option<&Original>) {
        if range.is_empty() && text.is_empty() {
            return;
        }
        let root = Arc::make_mut(&mut self.root);
        root.splice(range, text, orig);
        root.grow();
        // a root with one child, or none, is not necessary
        while let Kids::Inner(kids) = &self.root.kids
            && kids.len() <= 1
        {
            self.root = kids.first().cloned().unwrap_or_default();
        }
    }

    pub(crate) fn find(&self, by: By, target: usize) -> Option<Found<'_>> {
        let mut node = &*self.root;
        let mut before = Sum::default();
        loop {
            let mut found = None;
            for k in 0..node.len() {
                let hit = match by {
                    By::Bytes => target < before.bytes + node.bytes[k],
                    By::Chars => target < before.chars + node.chars[k],
                    By::Lines => node.lines[k] > 0 && target <= before.lines + node.lines[k],
                };
                if hit {
                    found = Some(k);
                    break;
                }
                before += node.sum(k);
            }
            let k = found?;
            match &node.kids {
                Kids::Inner(kids) => node = &kids[k],
                Kids::Leaf(entries) => {
                    return Some(Found {
                        before,
                        sum: node.sum(k),
                        entry: &entries[k],
                    });
                }
            }
        }
    }

    /// The entries in order, from the one that holds byte `off`.
    pub(crate) fn iter_from(&self, off: usize) -> impl Iterator<Item = Found<'_>> {
        let mut it = Iter {
            stack: Vec::new(),
            before: Sum::default(),
        };
        let mut node = &*self.root;
        loop {
            let mut k = 0;
            while k < node.len() && it.before.bytes + node.bytes[k] <= off {
                it.before += node.sum(k);
                k += 1;
            }
            it.stack.push((node, k));
            match &node.kids {
                Kids::Inner(kids) if k < kids.len() => node = &kids[k],
                _ => return it,
            }
        }
    }

    /// The broken rule of the tree, if one: the sums of each node, one depth, the sizes of nodes and pages.
    #[cfg(test)]
    pub(crate) fn audit(&self, orig: Option<&Original>) -> Result<(), String> {
        self.root.audit(orig, true).map(|_| ())
    }
}

impl Node {
    /// Puts new levels above a root that has too many children.
    fn grow(&mut self) {
        while self.len() > FAN {
            let parts = std::mem::take(self).split();
            *self = Node::empty(Kids::Inner(Vec::new()));
            self.replace_kids(0..0, parts);
        }
    }
}

/// The path to the next entry: each node from the root, with the child that comes next.
struct Iter<'a> {
    stack: Vec<(&'a Node, usize)>,
    before: Sum,
}

impl<'a> Iterator for Iter<'a> {
    type Item = Found<'a>;

    fn next(&mut self) -> Option<Found<'a>> {
        loop {
            let top = self.stack.last_mut()?;
            let (node, k) = *top;
            if k >= node.len() {
                self.stack.pop();
                if let Some(parent) = self.stack.last_mut() {
                    parent.1 += 1;
                }
                continue;
            }
            match &node.kids {
                Kids::Inner(kids) => self.stack.push((&kids[k], 0)),
                Kids::Leaf(entries) => {
                    top.1 += 1;
                    let found = Found {
                        before: self.before,
                        sum: node.sum(k),
                        entry: &entries[k],
                    };
                    self.before += found.sum;
                    return Some(found);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use proptest::prelude::*;

    use super::*;

    fn count(b: &[u8]) -> Sum {
        Sum {
            bytes: b.len(),
            chars: b.iter().filter(|&&c| (c as i8) >= -0x40).count(),
            lines: b.iter().filter(|&&c| c == b'\n').count(),
        }
    }

    fn text(t: &Tree, orig: Option<&Original>) -> Vec<u8> {
        t.iter_from(0)
            .flat_map(|f| f.bytes(orig).to_vec())
            .collect()
    }

    /// The char boundary at or before `i`.
    fn floor(m: &[u8], mut i: usize) -> usize {
        while i > 0 && i < m.len() && (m[i] as i8) < -0x40 {
            i -= 1;
        }
        i
    }

    /// One edit: where (a share of the text), how much it deletes, and what it types.
    #[derive(Clone, Debug)]
    struct Op {
        at: f64,
        del: usize,
        ins: String,
        hold: bool,
        drop: bool,
    }

    fn op() -> impl Strategy<Value = Op> {
        let ins = prop_oneof![
            5 => "[a-z é中😀\n]{0,12}",
            2 => "[a-z\n]{200,900}",
            1 => "[a-z\n]{2000,9000}",
        ];
        let del = prop_oneof![6 => 0usize..20, 2 => 0usize..3000, 1 => 0usize..40_000];
        (
            0.0f64..=1.0,
            del,
            ins,
            proptest::bool::weighted(0.1),
            proptest::bool::weighted(0.1),
        )
            .prop_map(|(at, del, ins, hold, drop)| Op {
                at,
                del,
                ins,
                hold,
                drop,
            })
    }

    /// Makes the edits on the tree and on the list of bytes, and compares all sums after each.
    fn run(
        mut tree: Tree,
        mut model: Vec<u8>,
        orig: Option<&Original>,
        ops: &[Op],
    ) -> Result<(), TestCaseError> {
        prop_assert_eq!(text(&tree, orig), model.clone());
        let mut held: Vec<(Tree, Vec<u8>)> = Vec::new();
        for o in ops {
            let at = floor(&model, (o.at * model.len() as f64) as usize);
            let end = floor(&model, (at + o.del).min(model.len())).max(at);
            if o.hold {
                held.push((tree.clone(), model.clone()));
            }
            if o.drop && !held.is_empty() {
                held.remove(0);
            }
            tree.replace(at..end, o.ins.as_bytes(), orig);
            model.splice(at..end, o.ins.bytes());
            prop_assert_eq!(tree.audit(orig), Ok(()));
            prop_assert_eq!(tree.total(), count(&model));
            prop_assert!(
                text(&tree, orig) == model,
                "the text differs after the edit at {}..{}",
                at,
                end
            );
        }
        for (copy, then) in &held {
            prop_assert_eq!(copy.audit(orig), Ok(()));
            prop_assert!(text(copy, orig) == *then, "an edit changed a copy");
        }
        searches(&tree, &model, orig)
    }

    /// Each search finds the entry that holds the place, with the sums before it.
    fn searches(tree: &Tree, model: &[u8], orig: Option<&Original>) -> Result<(), TestCaseError> {
        let total = count(model);
        for off in (0..total.bytes).step_by(total.bytes / 97 + 1) {
            let f = tree.find(By::Bytes, off).expect("a byte of the text");
            prop_assert!(f.before.bytes <= off && off < f.before.bytes + f.sum.bytes);
            prop_assert_eq!(f.before, count(&model[..f.before.bytes]));
            prop_assert_eq!(
                f.bytes(orig),
                &model[f.before.bytes..f.before.bytes + f.sum.bytes]
            );
        }
        for c in (0..total.chars).step_by(total.chars / 97 + 1) {
            let f = tree.find(By::Chars, c).expect("a char of the text");
            prop_assert!(f.before.chars <= c && c < f.before.chars + f.sum.chars);
        }
        for n in (1..=total.lines).step_by(total.lines / 97 + 1) {
            let f = tree.find(By::Lines, n).expect("a newline of the text");
            prop_assert!(f.before.lines < n && n <= f.before.lines + f.sum.lines);
        }
        prop_assert!(tree.find(By::Bytes, total.bytes).is_none());
        Ok(())
    }

    fn lines(n: usize) -> Vec<u8> {
        (0..n)
            .flat_map(|i| format!("row {i} é中\n").into_bytes())
            .collect()
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 24, failure_persistence: None, ..ProptestConfig::default() })]

        #[test]
        fn random_edits_of_typed_text_match_the_bytes(
            rows in 0usize..6000,
            ops in proptest::collection::vec(op(), 1..120),
        ) {
            let model = lines(rows);
            run(Tree::from_items(pages(&model)), model, None, &ops)?;
        }
    }

    #[test]
    fn random_edits_of_a_mapped_file_match_the_bytes() {
        saman::entry(|b| {
            let sb = raun::Sandbox::new();
            let path = sb.home().join("mapped.txt");
            let model = lines(20_000);
            let mut f = eitri::create_exclusive(b, &path, 0o600).expect("the file is made");
            f.write_all(&model).expect("written");
            drop(f);
            let orig = Original::open(b, &path).expect("mapped");
            let items: Vec<Item> = (0..model.len())
                .step_by(4096)
                .map(|at| {
                    let part = &model[at..model.len().min(at + 4096)];
                    Item {
                        sum: count(part),
                        entry: Entry::Mapped(at as u64),
                    }
                })
                .collect();
            let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig {
                cases: 12,
                failure_persistence: None,
                ..ProptestConfig::default()
            });
            let r = runner.run(&proptest::collection::vec(op(), 1..80), |ops| {
                run(
                    Tree::from_items(items.clone()),
                    model.clone(),
                    Some(&orig),
                    &ops,
                )
            });
            assert!(r.is_ok(), "{r:?}");
        })
        .unwrap();
    }

    #[test]
    fn loaded_pages_take_small_inserts_without_a_split() {
        let mut model = lines(20_000);
        let mut tree = Tree::from_items(pages(&model));
        let loaded = tree.iter_from(0).count();
        for k in (1..20).rev() {
            let at = floor(&model, k * model.len() / 20);
            tree.replace(at..at, &[b'x'; 32], None);
            model.splice(at..at, [b'x'; 32]);
        }
        assert_eq!(text(&tree, None), model);
        assert_eq!(tree.iter_from(0).count(), loaded, "an insert cut a page");
    }

    #[test]
    fn pages_stay_full_under_random_typing() {
        let mut model = lines(20_000);
        let mut tree = Tree::from_items(pages(&model));
        let mut at = 0usize;
        for i in 0..20_000usize {
            at = floor(&model, (at + 7919 * 131 + i) % model.len());
            tree.replace(at..at, b"typed ", None);
            model.splice(at..at, *b"typed ");
        }
        let entries = tree.iter_from(0).count();
        assert!(entries > 0, "the tree holds the text");
        let fill = model.len() as f64 / (entries * PAGE) as f64;
        assert!(fill >= 0.7, "the pages are {:.0} % full", fill * 100.0);
    }
}
