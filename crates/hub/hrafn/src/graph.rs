//! The reference graph of a view and its PageRank: which files the code leans on (Aider's repo map, by name).
//!
//! - **Nodes** are the view's files. A file passes rank to each other file that defines a name it references (the
//!   view's `ref` rows joined with its `symbol` rows on the name), weighted `sqrt(n) × m(name)` ([`weight`]); a file's
//!   own names pass nothing to itself.
//! - **Shape:** file → name → file. A file holds its names with their weights, a name holds its defining files. So a
//!   name that `u` files use and `d` files define costs `u + d` entries, not `u × d`.
//! - **PageRank:** damping [`DAMPING`], stopping when the L1 change is under [`TOLERANCE`] or after [`ITERATIONS`];
//!   the teleport and the dangling files' mass go by the personalisation vector (uniform, or the focus files). A
//!   file's rank is split over its references by weight to rank `(file, name)` definitions.
//! - **Order:** two ranks are compared as whole numbers of 1e-12 [`steps`], then by path: the order in which a sum is
//!   made never decides it.
//! - **Scope** `code` leaves tests and docs out of the walk (a mask on the one graph, not a second graph).
//! - **Cache:** the graph and its unpersonalised ranks per view live in the memo (`memo.rs`) until the store changes:
//!   each change of the file frees them. At most [`CACHE_BYTES`] of them (by [`Graph::bytes`]' estimate), the least
//!   recently used going first; a graph larger than that is for the question that built it, and is not kept.

use crate::files::Class;
use crate::memo;
use crate::store::{CodeStore, StoreError};
use crate::tree::View;
use rusqlite::{Connection, params};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use urdr::Version;

pub const DAMPING: f64 = 0.85;
pub const TOLERANCE: f64 = 1e-6;
pub const ITERATIONS: usize = 100;
/// The graph cache's budget, by [`Graph::bytes`]' estimate: past it the least recently used views' graphs go.
pub const CACHE_BYTES: usize = 16 << 20;
/// A name defined in more files than this is weighed down.
const WIDE: usize = 5;

/// The bit of [`Use::name`] that says the file defines the name too.
const OWN: u32 = 1 << 31;

/// A name that a file references: the name's id, with [`OWN`], and how heavy (before the request's named boost).
#[derive(Clone, Copy, Debug)]
struct Use {
    name: u32,
    w: f32,
}

/// A view's reference graph.
pub(crate) struct Graph {
    pub paths: Vec<String>,
    /// Each file's parse key (`file.parse`): the key of its `symbol` and `ref` rows, which files of one content share.
    pub parses: Vec<String>,
    /// Whether each file is code (not a test or docs).
    pub code: Vec<bool>,
    /// Each file's class.
    pub class: Vec<Class>,
    pub names: Vec<String>,
    by_path: HashMap<String, u32>,
    /// The files that hold each parse key.
    of_parse: HashMap<String, Vec<u32>>,
    /// File `i` references `uses[start[i]..start[i + 1]]`.
    start: Vec<u32>,
    uses: Vec<Use>,
    /// Name `k` is defined in the files `defs[def_start[k]..def_start[k + 1]]`, each once, in the order of the files.
    def_start: Vec<u32>,
    defs: Vec<u32>,
    rank_all: OnceLock<Vec<f64>>,
    rank_code: OnceLock<Vec<f64>>,
}

/// How heavy a reference is: `sqrt(n)`, × 10 for a name the request names, × 10 for a long compound name (snake,
/// kebab or camel case, 8 characters or more), × 0.1 for a `_`-private name, × 0.1 for a name defined in more than 5
/// files.
pub fn weight(name: &str, n: u32, definers: usize, named: bool) -> f64 {
    let mut m = 1.0;
    if named {
        m *= 10.0;
    }
    let compound = name.contains('_')
        || name.contains('-')
        || (name.chars().any(char::is_uppercase) && name.chars().any(char::is_lowercase));
    if compound && name.chars().count() >= 8 {
        m *= 10.0;
    }
    if name.starts_with('_') {
        m *= 0.1;
    }
    if definers > WIDE {
        m *= 0.1;
    }
    (n as f64).sqrt() * m
}

/// The view's parsed files (`?1` the view's tree); a file listed unparsed has no definitions or references.
pub const FILES_SQL: &str =
    "select f.path, f.parse, f.class from file f where f.parse is not null and f.parsed = 1
  and f.tree = (select max(o.tree) from file o where o.tree in (0, ?1) and o.path = f.path)";

impl Graph {
    /// One pass over `file`, `symbol` and `ref`, keeping the view's parse keys (each is every file of the view that
    /// holds it).
    fn build(c: &Connection, view: View) -> rusqlite::Result<Graph> {
        let mut paths = Vec::new();
        let mut parses = Vec::new();
        let mut of_parse: HashMap<String, Vec<u32>> = HashMap::new();
        let mut code = Vec::new();
        let mut class = Vec::new();
        let mut by_path = HashMap::new();
        {
            let mut q = c.prepare(FILES_SQL)?;
            let mut it = q.query(params![view.tree()])?;
            while let Some(r) = it.next()? {
                let path: String = r.get(0)?;
                by_path.insert(path.clone(), paths.len() as u32);
                paths.push(path);
                let parse: String = r.get(1)?;
                of_parse
                    .entry(parse.clone())
                    .or_default()
                    .push(paths.len() as u32 - 1);
                parses.push(parse);
                let c = match r.get_ref(2)?.as_str()? {
                    "test" => Class::Test,
                    "docs" => Class::Docs,
                    _ => Class::Code,
                };
                code.push(c == Class::Code);
                class.push(c);
            }
        }
        // the nodes of a parse key the view sees
        let nodes = |parse: &str| of_parse.get(parse).map_or(&[][..], Vec::as_slice);
        let mut names: Vec<String> = Vec::new();
        let mut name_ix: HashMap<String, u32> = HashMap::new();
        // (name, file) for each definition
        let mut defined: Vec<(u32, u32)> = Vec::new();
        {
            let mut q = c.prepare("select parse, name from symbol")?;
            let mut it = q.query([])?;
            while let Some(r) = it.next()? {
                let held = nodes(r.get_ref(0)?.as_str()?);
                if held.is_empty() {
                    continue;
                }
                let name = r.get_ref(1)?.as_str()?;
                let k = match name_ix.get(name) {
                    Some(&k) => k,
                    None => {
                        let k = names.len() as u32;
                        name_ix.insert(name.to_string(), k);
                        names.push(name.to_string());
                        k
                    }
                };
                defined.extend(held.iter().map(|&v| (k, v)));
            }
        }
        defined.sort_unstable();
        defined.dedup();
        let mut def_start = vec![0u32; names.len() + 1];
        for &(k, _) in &defined {
            def_start[k as usize + 1] += 1;
        }
        for k in 0..names.len() {
            def_start[k + 1] += def_start[k];
        }
        let defs: Vec<u32> = defined.iter().map(|d| d.1).collect();
        drop(defined);
        // (file, use) for each reference that can pass rank, in the table's order
        let mut used: Vec<(u32, Use)> = Vec::new();
        {
            let mut q = c.prepare("select parse, name, n from ref")?;
            let mut it = q.query([])?;
            while let Some(r) = it.next()? {
                let held = nodes(r.get_ref(0)?.as_str()?);
                if held.is_empty() {
                    continue;
                }
                let name = r.get_ref(1)?.as_str()?;
                let Some(&k) = name_ix.get(name) else {
                    continue;
                };
                let of = &defs[def_start[k as usize] as usize..def_start[k as usize + 1] as usize];
                let w = weight(name, r.get(2)?, of.len(), false) as f32;
                for &u in held {
                    let own = of.binary_search(&u).is_ok();
                    // a name that only the file itself defines passes nothing
                    if own && of.len() == 1 {
                        continue;
                    }
                    let name = if own { k | OWN } else { k };
                    used.push((u, Use { name, w }));
                }
            }
        }
        // count, offsets, fill: each file's list is written once, in place
        let mut start = vec![0u32; paths.len() + 1];
        for &(u, _) in &used {
            start[u as usize + 1] += 1;
        }
        for u in 0..paths.len() {
            start[u + 1] += start[u];
        }
        let mut at = start.clone();
        let mut uses = vec![Use { name: 0, w: 0.0 }; used.len()];
        for (u, one) in used {
            uses[at[u as usize] as usize] = one;
            at[u as usize] += 1;
        }
        Ok(Graph {
            paths,
            parses,
            code,
            class,
            names,
            by_path,
            of_parse,
            start,
            uses,
            def_start,
            defs,
            rank_all: OnceLock::new(),
            rank_code: OnceLock::new(),
        })
    }

    /// The files of the view that hold PARSE's content.
    pub fn nodes_of(&self, parse: &str) -> &[u32] {
        self.of_parse.get(parse).map_or(&[][..], Vec::as_slice)
    }

    pub fn len(&self) -> usize {
        self.paths.len()
    }

    pub fn node(&self, path: &str) -> Option<u32> {
        self.by_path.get(path).copied()
    }

    fn uses_of(&self, u: usize) -> &[Use] {
        &self.uses[self.start[u] as usize..self.start[u + 1] as usize]
    }

    /// Where name K's defining files are in `defs`.
    fn at_of(&self, k: usize) -> std::ops::Range<usize> {
        self.def_start[k] as usize..self.def_start[k + 1] as usize
    }

    /// Which files the walk takes.
    fn active(&self, code_only: bool) -> Vec<bool> {
        if code_only {
            self.code.clone()
        } else {
            vec![true; self.len()]
        }
    }

    /// A reference's weight with the request's named boost.
    fn w(one: &Use, named: &[bool]) -> f64 {
        let w = one.w as f64;
        let k = (one.name & !OWN) as usize;
        if named.get(k).copied().unwrap_or(false) {
            w * 10.0
        } else {
            w
        }
    }

    /// Each file's sum of the weights it passes on: each reference once for each other active definer of its name.
    fn totals(&self, active: &[bool], named: &[bool]) -> Vec<f64> {
        let live: Vec<u32> = (0..self.names.len())
            .map(|k| {
                self.defs[self.at_of(k)]
                    .iter()
                    .filter(|&&v| active[v as usize])
                    .count() as u32
            })
            .collect();
        (0..self.len())
            .map(|u| {
                if !active[u] {
                    return 0.0;
                }
                self.uses_of(u)
                    .iter()
                    .map(|one| {
                        let own = u32::from(one.name & OWN != 0);
                        Self::w(one, named) * f64::from(live[(one.name & !OWN) as usize] - own)
                    })
                    .sum()
            })
            .collect()
    }

    /// The personalisation: the focus files the walk takes, else every file it takes, each equal.
    fn teleport(&self, active: &[bool], focus: &[u32]) -> Vec<f64> {
        let mut p = vec![0.0; self.len()];
        let chosen: Vec<u32> = focus
            .iter()
            .copied()
            .filter(|&i| active[i as usize])
            .collect();
        if chosen.is_empty() {
            let n = active.iter().filter(|a| **a).count().max(1) as f64;
            for (i, a) in active.iter().enumerate() {
                if *a {
                    p[i] = 1.0 / n;
                }
            }
        } else {
            for &i in &chosen {
                p[i as usize] += 1.0 / chosen.len() as f64;
            }
        }
        p
    }

    /// How many references and definitions the graph holds.
    fn entries(&self) -> (usize, usize) {
        (self.uses.len(), self.defs.len())
    }

    /// The files' PageRank: by FOCUS (none: uniform), with NAMED names' references boosted, over the active files.
    pub fn pagerank(&self, code_only: bool, focus: &[u32], named: &[bool]) -> Vec<f64> {
        let active = self.active(code_only);
        let p = self.teleport(&active, focus);
        let n = self.len();
        let total = self.totals(&active, named);
        let live = active.iter().filter(|a| **a).count().max(1) as f64;
        let mut r: Vec<f64> = active
            .iter()
            .map(|&a| if a { 1.0 / live } else { 0.0 })
            .collect();
        let mut next = vec![0.0; n];
        let mut flow = Flow::of(self);
        for _ in 0..ITERATIONS {
            next.iter_mut().for_each(|x| *x = 0.0);
            flow.clear();
            let mut dangling = 0.0;
            for u in 0..n {
                if !active[u] {
                    continue;
                }
                if total[u] == 0.0 {
                    dangling += r[u];
                    continue;
                }
                flow.give(self, u, DAMPING * r[u] / total[u], named);
            }
            for k in 0..self.names.len() {
                flow.take(self, k, |v, got| {
                    if active[v as usize] {
                        next[v as usize] += got;
                    }
                });
            }
            let base = DAMPING * dangling + (1.0 - DAMPING);
            for v in 0..n {
                next[v] += base * p[v];
            }
            let err: f64 = next.iter().zip(&r).map(|(a, b)| (a - b).abs()).sum();
            std::mem::swap(&mut r, &mut next);
            if err < TOLERANCE {
                break;
            }
        }
        r
    }

    /// The unpersonalised rank, computed once.
    pub fn rank(&self, code_only: bool) -> &[f64] {
        let cell = if code_only {
            &self.rank_code
        } else {
            &self.rank_all
        };
        cell.get_or_init(|| self.pagerank(code_only, &[], &[]))
    }

    /// The definitions' ranks: each active file's RANK split over its references by weight, summed per `(file, name)`.
    pub fn definitions(
        &self,
        rank: &[f64],
        code_only: bool,
        named: &[bool],
    ) -> HashMap<(u32, u32), f64> {
        let active = self.active(code_only);
        let total = self.totals(&active, named);
        let mut flow = Flow::of(self);
        for (u, &ru) in rank.iter().enumerate() {
            if active[u] && ru != 0.0 && total[u] != 0.0 {
                flow.give(self, u, ru / total[u], named);
            }
        }
        let mut out = HashMap::new();
        for k in 0..self.names.len() {
            flow.take(self, k, |v, got| {
                // nothing: no other file passes this definition any rank
                if got > 0.0 && active[v as usize] {
                    *out.entry((v, k as u32)).or_insert(0.0) += got;
                }
            });
        }
        out
    }

    /// Which names NAMES picks, by name id.
    pub fn named(&self, names: &[String]) -> Vec<bool> {
        if names.is_empty() {
            return Vec::new();
        }
        self.names.iter().map(|n| names.contains(n)).collect()
    }

    /// An estimate of the memory the graph holds: its strings (the paths twice, with the index's), the edges, and per
    /// file the offsets, the class and its flag and both cached ranks.
    pub fn bytes(&self) -> usize {
        let strings: usize = self
            .paths
            .iter()
            .chain(&self.paths)
            .chain(&self.parses)
            .chain(&self.names)
            .map(|s| s.len() + 24)
            .sum();
        strings
            + self.uses.len() * std::mem::size_of::<Use>()
            + (self.defs.len() + self.def_start.len()) * 4
            + self.len() * (4 + 1 + 1 + 8 + 8 + 8)
    }
}

/// What the files of one step pass to the names: apart, what a file passes to a name it defines itself, so that it
/// reaches each other definer and not the file. Only sums, never a difference: nothing given is exactly 0.
struct Flow {
    /// Per name: from the files that do not define it.
    from_others: Vec<f64>,
    /// Per entry of `defs`: from that file to its own name.
    from_own: Vec<f64>,
}

impl Flow {
    fn of(g: &Graph) -> Flow {
        Flow {
            from_others: vec![0.0; g.names.len()],
            from_own: vec![0.0; g.defs.len()],
        }
    }

    fn clear(&mut self) {
        self.from_others.iter_mut().for_each(|x| *x = 0.0);
        self.from_own.iter_mut().for_each(|x| *x = 0.0);
    }

    /// File U gives SHARE times the weight of each of its references.
    fn give(&mut self, g: &Graph, u: usize, share: f64, named: &[bool]) {
        for one in g.uses_of(u) {
            let k = (one.name & !OWN) as usize;
            let given = share * Graph::w(one, named);
            if one.name & OWN == 0 {
                self.from_others[k] += given;
                continue;
            }
            let at = g.at_of(k);
            if let Ok(i) = g.defs[at.clone()].binary_search(&(u as u32)) {
                self.from_own[at.start + i] += given;
            }
        }
    }

    /// Calls TO for each file that defines name K, with parts whose sum is what the others gave.
    fn take(&self, g: &Graph, k: usize, mut to: impl FnMut(u32, f64)) {
        let at = g.at_of(k);
        let mut before = self.from_others[k];
        for i in at.clone() {
            to(g.defs[i], before);
            before += self.from_own[i];
        }
        let mut after = 0.0;
        for i in at.rev() {
            to(g.defs[i], after);
            after += self.from_own[i];
        }
    }
}

/// A rank as a whole number of 1e-12 steps: what two ranks are compared by.
pub(crate) fn steps(rank: f64) -> i64 {
    (rank * 1e12).round() as i64
}

/// The bytes of the graphs that the caches of this process keep (the memory's owner `search graph`).
static BYTES: draugr::heap::Tally = draugr::heap::Tally::new();

/// The estimated memory of every kept graph of this process.
#[must_use]
pub fn kept_graph_bytes() -> u64 {
    BYTES.bytes()
}

/// The graph cache of the memo: views' graphs within [`CACHE_BYTES`], least recently used first. All of them are of one
/// version of the store (`memo.rs` says what a version vouches for).
#[derive(Default)]
pub(crate) struct Graphs {
    /// The version the reads that built them began after; none: nothing is kept yet.
    at: Option<Version>,
    views: Vec<(View, Arc<Graph>)>,
    /// What [`BYTES`] counts of this cache; none before its first graph.
    counted: Option<draugr::heap::Held>,
}

impl Graphs {
    /// VIEW's graph, when it holds all that a read at NOW has to have.
    fn at(&mut self, view: View, now: Version) -> Option<Arc<Graph>> {
        self.at?.reaches(now).then(|| self.get(view))?
    }

    /// VIEW's graph G, built by a read that began after NOW. The graphs of an older version go; when the kept ones are of
    /// a newer version, G is not kept.
    fn keep(&mut self, view: View, now: Version, g: Arc<Graph>) {
        match self.at {
            Some(at) if at == now => {}
            Some(at) if at.reaches(now) => return,
            _ => {
                self.views.clear();
                self.at = Some(now);
            }
        }
        self.put(view, g);
    }

    /// The store is at NOW: what was built before it goes, and a read that began before it keeps nothing.
    pub fn clear(&mut self, now: Version) {
        self.views.clear();
        self.at = Some(now);
        self.count();
    }

    fn count(&mut self) {
        let bytes = self.bytes();
        match &mut self.counted {
            Some(held) => held.resize(bytes),
            None => self.counted = Some(BYTES.hold(bytes)),
        }
    }

    fn bytes(&self) -> usize {
        self.views.iter().map(|(_, g)| g.bytes()).sum()
    }

    fn get(&mut self, view: View) -> Option<Arc<Graph>> {
        let i = self.views.iter().position(|(v, _)| *v == view)?;
        let e = self.views.remove(i);
        let g = e.1.clone();
        self.views.push(e);
        Some(g)
    }

    fn put(&mut self, view: View, g: Arc<Graph>) {
        self.put_within(view, g, CACHE_BYTES);
    }

    /// VIEW's graph G, the most recent; then the least recently used go until the cache is within LIMIT bytes. A G that
    /// alone is over it is not kept.
    fn put_within(&mut self, view: View, g: Arc<Graph>, limit: usize) {
        self.views.retain(|(v, _)| *v != view);
        if g.bytes() <= limit {
            self.views.push((view, g));
            while self.bytes() > limit {
                self.views.remove(0);
            }
        }
        self.count();
    }
}

/// VIEW's graph, from the memo or built (and whether it was built now), inside a read that began after the store's version
/// NOW. It is built with no lock held.
pub(crate) fn graph_of(
    c: &Connection,
    m: &memo::Shared,
    now: Version,
    view: View,
) -> rusqlite::Result<(Arc<Graph>, bool)> {
    let kept = memo::lock(m).graphs.at(view, now);
    if let Some(g) = kept {
        return Ok((g, false));
    }
    let g = Arc::new(Graph::build(c, view)?);
    memo::lock(m).graphs.keep(view, now, g.clone());
    Ok((g, true))
}

/// The estimated memory of the store's cached graphs (none until a map, a rank or usages asked).
pub fn cache_bytes(store: &CodeStore) -> usize {
    memo::lock(&store.memo()).graphs.bytes()
}

/// The references and definitions that the store's cached graphs hold.
pub fn cache_entries(store: &CodeStore) -> (usize, usize) {
    let memo = store.memo();
    let memo = memo::lock(&memo);
    memo.graphs
        .views
        .iter()
        .map(|(_, g)| g.entries())
        .fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1))
}

/// What [`file_ranks`] asks.
#[derive(Clone, Debug, Default)]
pub struct RankAsk {
    /// Files to centre on (paths); none: the unpersonalised rank.
    pub focus: Vec<String>,
    /// Names whose references weigh 10 times more.
    pub names: Vec<String>,
    /// Tests and docs left out of the walk.
    pub code_only: bool,
}

/// The view's files by rank, best first, and whether the graph was built for this call.
pub async fn file_ranks(
    store: &CodeStore,
    view: View,
    ask: &RankAsk,
) -> Result<(Vec<(String, f64)>, bool), StoreError> {
    let (memo, now) = (store.memo(), store.version());
    let ask = ask.clone();
    Ok(store
        .handle()
        .read(move |c| {
            let (g, built) = graph_of(c, &memo, now, view)?;
            let focus: Vec<u32> = ask.focus.iter().filter_map(|p| g.node(p)).collect();
            let named = g.named(&ask.names);
            let rank = if focus.is_empty() && named.is_empty() {
                g.rank(ask.code_only).to_vec()
            } else {
                g.pagerank(ask.code_only, &focus, &named)
            };
            let mut out: Vec<(String, f64)> = rank
                .iter()
                .enumerate()
                .filter(|(i, _)| !ask.code_only || g.code[*i])
                .map(|(i, r)| (g.paths[i].clone(), *r))
                .collect();
            out.sort_by(|a, b| steps(b.1).cmp(&steps(a.1)).then_with(|| a.0.cmp(&b.0)));
            Ok((out, built))
        })
        .await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::TreeId;

    /// A graph of N files and no edges, for the cache's arithmetic.
    fn sized(n: usize) -> Arc<Graph> {
        let paths: Vec<String> = (0..n).map(|i| format!("f{i:06}")).collect();
        Arc::new(Graph {
            by_path: HashMap::new(),
            of_parse: HashMap::new(),
            parses: paths.clone(),
            code: vec![true; n],
            class: vec![Class::Code; n],
            names: Vec::new(),
            start: vec![0; n + 1],
            uses: Vec::new(),
            def_start: vec![0],
            defs: Vec::new(),
            paths,
            rank_all: OnceLock::new(),
            rank_code: OnceLock::new(),
        })
    }

    fn views(g: &Graphs) -> Vec<View> {
        g.views.iter().map(|(v, _)| *v).collect()
    }

    /// The cache keeps graphs within its byte budget, letting go of the least recently used first.
    #[test]
    fn the_cache_keeps_to_its_byte_budget() {
        let one = sized(1000).bytes();
        let limit = 3 * one + one / 2;
        let t = |i| View::Tree(TreeId(i));
        let mut g = Graphs::default();
        g.put_within(View::Base, sized(1000), limit);
        g.put_within(t(1), sized(1000), limit);
        g.put_within(t(2), sized(1000), limit);
        assert_eq!(views(&g), [View::Base, t(1), t(2)]);
        assert!(g.get(t(1)).is_some(), "used: now the most recent");
        g.put_within(t(3), sized(1000), limit);
        assert_eq!(
            views(&g),
            [t(2), t(1), t(3)],
            "the base was the least recently used"
        );
        assert!(g.bytes() <= limit);
        g.put_within(t(4), sized(10_000), limit);
        assert_eq!(
            views(&g),
            [t(2), t(1), t(3)],
            "a graph over the budget alone is not kept"
        );
    }

    /// A graph larger than the budget is for the question that built it, and is not kept.
    #[test]
    fn a_graph_over_the_limit_answers_and_is_not_kept() {
        let big = sized(40);
        assert!(big.bytes() > 1_000, "{}", big.bytes());
        let mut g = Graphs::default();
        g.put_within(View::Base, big.clone(), 1_000);
        assert_eq!(big.len(), 40, "the answer's graph is whole");
        assert_eq!(g.bytes(), 0);
    }
}
