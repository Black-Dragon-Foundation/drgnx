//! The runners' resource graph (Task 39): who holds what and who waits on whom.
//!
//! - **Nodes:** runner, slot, job, stage, reservation, output-folder lease, cache, image, artifact, disk item and
//!   waiter, each named `kind:name`. **Edges:** `runs_in` (job → slot), `holds` (job → reservation or lease), `uses`
//!   (job → image, cache or artifact), `waits_for` (job → the job, reservation or resource it waits on, with the
//!   reason), `stored_on` (disk item → runner) and `evicts` (order → disk item).
//! - [`build`] makes the graph from [`Facts`], what the queue and the disk register know now; it is pure.
//! - Every change of the edge set is one [`Event`] ([`diff`]); the events go to `runtime.db` (`graph_event`, migration
//!   19) and are pruned at 14 days ([`prune`]), so [`at`] can rebuild the graph of a past time.
//! - [`why`] follows a job's `waits_for` edges to the root; [`uses`] lists who holds or last used an item.

use std::collections::{BTreeMap, BTreeSet};

/// What a node stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Runner,
    Slot,
    Job,
    Stage,
    Reservation,
    Lease,
    Cache,
    Image,
    Artifact,
    DiskItem,
    Waiter,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Runner => "runner",
            Kind::Slot => "slot",
            Kind::Job => "job",
            Kind::Stage => "stage",
            Kind::Reservation => "reservation",
            Kind::Lease => "lease",
            Kind::Cache => "cache",
            Kind::Image => "image",
            Kind::Artifact => "artifact",
            Kind::DiskItem => "disk",
            Kind::Waiter => "waiter",
        }
    }
}

/// A node's id: `kind:name`.
pub fn node(kind: Kind, name: &str) -> String {
    format!("{}:{name}", kind.name())
}

/// What an edge says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rel {
    RunsIn,
    Holds,
    Uses,
    WaitsFor,
    StoredOn,
    Evicts,
}

impl Rel {
    pub fn name(self) -> &'static str {
        match self {
            Rel::RunsIn => "runs_in",
            Rel::Holds => "holds",
            Rel::Uses => "uses",
            Rel::WaitsFor => "waits_for",
            Rel::StoredOn => "stored_on",
            Rel::Evicts => "evicts",
        }
    }

    pub fn parse(s: &str) -> Option<Rel> {
        [
            Rel::RunsIn,
            Rel::Holds,
            Rel::Uses,
            Rel::WaitsFor,
            Rel::StoredOn,
            Rel::Evicts,
        ]
        .into_iter()
        .find(|r| r.name() == s)
    }
}

/// One edge: FROM to TO, with a note (a `waits_for`'s reason).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Edge {
    pub from: String,
    pub to: String,
    pub rel: Rel,
    pub note: String,
}

/// A running job: where it runs and what it holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Running {
    pub job: String,
    pub stage: Option<String>,
    pub runner: String,
    /// The slot it runs in, from 1 on its runner ([`slots`]).
    pub slot: u32,
    pub reserve_mib: u64,
    /// When its reservation is expected to end (epoch seconds), from its history.
    pub until: Option<u64>,
}

/// What a waiting job waits on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WaitOn {
    /// Another job (a `needs`).
    Job(String),
    /// The memory a running job reserves.
    Memory { holder: String },
    /// An output-folder lease a running job holds (`dir`).
    Lease { dir: String, holder: String },
    /// Something with no holder in the graph (pressure, the battery, a gap): a resource named by its words.
    Resource(String),
}

/// A waiting job and the reason it waits, in words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Waiting {
    pub job: String,
    pub stage: Option<String>,
    pub on: WaitOn,
    pub reason: String,
}

/// What the queue and the disk register know now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    pub running: Vec<Running>,
    pub waiting: Vec<Waiting>,
    /// `(job, Image | Cache | Artifact, name)`.
    pub uses: Vec<(String, Kind, String)>,
    /// `(item, runner)`.
    pub stored: Vec<(String, String)>,
    /// `(order, item)`.
    pub evicting: Vec<(String, String)>,
}

/// The graph at one moment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Graph {
    pub nodes: BTreeMap<String, Kind>,
    pub edges: BTreeSet<Edge>,
}

impl Graph {
    fn add(&mut self, from: (Kind, &str), to: (Kind, &str), rel: Rel, note: &str) {
        self.nodes.insert(node(from.0, from.1), from.0);
        self.nodes.insert(node(to.0, to.1), to.0);
        self.edges.insert(Edge {
            from: node(from.0, from.1),
            to: node(to.0, to.1),
            rel,
            note: note.to_string(),
        });
    }

    /// The edges out of NODE.
    pub fn out<'a>(&'a self, from: &'a str) -> impl Iterator<Item = &'a Edge> {
        self.edges.iter().filter(move |e| e.from == from)
    }

    /// The edges into NODE.
    pub fn into<'a>(&'a self, to: &'a str) -> impl Iterator<Item = &'a Edge> {
        self.edges.iter().filter(move |e| e.to == to)
    }

    /// The subgraph within DEPTH edges of NODE (either direction).
    pub fn around(&self, centre: &str, depth: u32) -> Graph {
        let mut seen: BTreeSet<String> = BTreeSet::from([centre.to_string()]);
        let mut edges: BTreeSet<Edge> = BTreeSet::new();
        let mut frontier = vec![centre.to_string()];
        for _ in 0..depth {
            let mut next = vec![];
            for n in &frontier {
                for e in self.edges.iter().filter(|e| &e.from == n || &e.to == n) {
                    edges.insert(e.clone());
                    for end in [&e.from, &e.to] {
                        if seen.insert(end.clone()) {
                            next.push(end.clone());
                        }
                    }
                }
            }
            frontier = next;
        }
        let nodes = seen
            .into_iter()
            .filter_map(|n| self.nodes.get(&n).map(|k| (n, *k)))
            .collect();
        Graph { nodes, edges }
    }
}

/// The slot of each of JOBS, the jobs that run on RUNNER now, in their order. A job keeps the slot that LAST, the graph of
/// the look before, has it in for as long as it runs there; a new job takes the lowest slot that is free. So a job that
/// comes or goes changes no edge of another one.
pub fn slots(last: &Graph, runner: &str, jobs: &[&str]) -> Vec<u32> {
    let here = format!("{}/", node(Kind::Slot, runner));
    let was: BTreeMap<&str, u32> = last
        .edges
        .iter()
        .filter(|e| e.rel == Rel::RunsIn)
        .filter_map(|e| Some((e.from.as_str(), e.to.strip_prefix(&here)?.parse().ok()?)))
        .collect();
    let kept: Vec<Option<u32>> = jobs
        .iter()
        .map(|j| was.get(node(Kind::Job, j).as_str()).copied())
        .collect();
    let taken: BTreeSet<u32> = kept.iter().flatten().copied().collect();
    let mut free = (1..).filter(|n| !taken.contains(n));
    kept.into_iter()
        .filter_map(|k| k.or_else(|| free.next()))
        .collect()
}

/// The graph of FACTS: a running job `runs_in` its slot (which is on its runner) and `holds` its reservation; a
/// waiting job `waits_for` the job, reservation or resource it waits on.
pub fn build(f: &Facts) -> Graph {
    let mut g = Graph::default();
    for r in &f.running {
        let slot = format!("{}/{}", r.runner, r.slot);
        g.add(
            (Kind::Job, &r.job),
            (Kind::Slot, &slot),
            Rel::RunsIn,
            &format!("on {}", r.runner),
        );
        g.add(
            (Kind::Slot, &slot),
            (Kind::Runner, &r.runner),
            Rel::StoredOn,
            "",
        );
        let note = match r.until {
            Some(t) => format!("{} MiB until {t}", r.reserve_mib),
            None => format!("{} MiB", r.reserve_mib),
        };
        g.add(
            (Kind::Job, &r.job),
            (Kind::Reservation, &r.job),
            Rel::Holds,
            &note,
        );
        if let Some(s) = &r.stage {
            g.add((Kind::Job, &r.job), (Kind::Stage, s), Rel::Uses, "stage");
        }
    }
    for w in &f.waiting {
        g.nodes.insert(node(Kind::Waiter, &w.job), Kind::Waiter);
        g.add(
            (Kind::Job, &w.job),
            (Kind::Waiter, &w.job),
            Rel::Uses,
            "queued",
        );
        if let Some(s) = &w.stage {
            g.add((Kind::Job, &w.job), (Kind::Stage, s), Rel::Uses, "stage");
        }
        match &w.on {
            WaitOn::Job(j) => g.add(
                (Kind::Job, &w.job),
                (Kind::Job, j),
                Rel::WaitsFor,
                &w.reason,
            ),
            WaitOn::Memory { holder } => g.add(
                (Kind::Job, &w.job),
                (Kind::Reservation, holder),
                Rel::WaitsFor,
                &w.reason,
            ),
            WaitOn::Lease { dir, holder } => {
                g.add(
                    (Kind::Job, holder),
                    (Kind::Lease, dir),
                    Rel::Holds,
                    "output folder",
                );
                g.add(
                    (Kind::Job, &w.job),
                    (Kind::Lease, dir),
                    Rel::WaitsFor,
                    &w.reason,
                );
            }
            WaitOn::Resource(r) => g.add(
                (Kind::Job, &w.job),
                (Kind::Waiter, r),
                Rel::WaitsFor,
                &w.reason,
            ),
        }
    }
    for (job, kind, name) in &f.uses {
        // an output folder is held, not used: a lease is exclusive
        let rel = if *kind == Kind::Lease {
            Rel::Holds
        } else {
            Rel::Uses
        };
        g.add((Kind::Job, job), (*kind, name), rel, "");
    }
    for (item, runner) in &f.stored {
        g.add(
            (Kind::DiskItem, item),
            (Kind::Runner, runner),
            Rel::StoredOn,
            "",
        );
    }
    for (order, item) in &f.evicting {
        g.add(
            (Kind::Waiter, order),
            (Kind::DiskItem, item),
            Rel::Evicts,
            "",
        );
    }
    g
}

/// A change of the edge set at a time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub at: u64,
    /// `add` or `del`.
    pub add: bool,
    pub edge: Edge,
}

/// The events that turn OLD into NEW at NOW (each edge that appeared or went; a changed note is a del and an add).
pub fn diff(old: &Graph, new: &Graph, now: u64) -> Vec<Event> {
    let mut out = vec![];
    for e in old.edges.difference(&new.edges) {
        out.push(Event {
            at: now,
            add: false,
            edge: e.clone(),
        });
    }
    for e in new.edges.difference(&old.edges) {
        out.push(Event {
            at: now,
            add: true,
            edge: e.clone(),
        });
    }
    out
}

// The queue keeps the graph in two parts: the jobs' (tens of edges, built when a job changes) and the disk items'
// (thousands, kept as each machine's sorted ids, compared when that machine's items change). Together they are the
// graph of [`build`], and their events together are those of [`diff`].

/// Each machine's disk items, sorted.
pub type Stored = BTreeMap<String, Vec<String>>;

/// The edge that says ITEM is on RUNNER.
fn stored_edge(item: &str, runner: &str) -> Edge {
    Edge {
        from: node(Kind::DiskItem, item),
        to: node(Kind::Runner, runner),
        rel: Rel::StoredOn,
        note: String::new(),
    }
}

/// The events for the disk items of RUNNER that went or came between OLD and NEW, both sorted with no item twice.
pub fn stored_diff(runner: &str, old: &[String], new: &[String], now: u64) -> Vec<Event> {
    let (mut a, mut b) = (0, 0);
    let mut out = vec![];
    let mut say = |add: bool, item: &str| {
        out.push(Event {
            at: now,
            add,
            edge: stored_edge(item, runner),
        });
    };
    loop {
        match (old.get(a), new.get(b)) {
            (Some(x), Some(y)) if x == y => (a, b) = (a + 1, b + 1),
            (Some(x), Some(y)) if x < y => {
                say(false, x);
                a += 1;
            }
            (_, Some(y)) => {
                say(true, y);
                b += 1;
            }
            (Some(x), None) => {
                say(false, x);
                a += 1;
            }
            (None, None) => return out,
        }
    }
}

/// EVENTS of both parts in [`diff`]'s order: what went before what came, each in the order of the edges.
pub fn in_diff_order(events: &mut [Event]) {
    events.sort_by(|a, b| (a.add, &a.edge).cmp(&(b.add, &b.edge)));
}

/// The whole graph: JOBS with the edge of each item of STORED.
pub fn with_stored(jobs: &Graph, stored: &Stored) -> Graph {
    let mut g = jobs.clone();
    for (item, runner) in stored
        .iter()
        .flat_map(|(r, items)| items.iter().map(move |i| (i, r)))
    {
        g.add(
            (Kind::DiskItem, item),
            (Kind::Runner, runner),
            Rel::StoredOn,
            "",
        );
    }
    g
}

/// [`with_stored`] undone: the jobs' part of WHOLE, and its disk items.
pub fn split(whole: Graph) -> (Graph, Stored) {
    let (item, runner) = (node(Kind::DiskItem, ""), node(Kind::Runner, ""));
    let mut stored = Stored::new();
    let mut jobs = Graph::default();
    for e in whole.edges {
        let found = (e.rel == Rel::StoredOn)
            .then(|| Some((e.from.strip_prefix(&item)?, e.to.strip_prefix(&runner)?)))
            .flatten();
        match found {
            Some((i, r)) => stored.entry(r.to_owned()).or_default().push(i.to_owned()),
            None => {
                jobs.edges.insert(e);
            }
        }
    }
    jobs.settle();
    stored.values_mut().for_each(|items| items.sort());
    (jobs, stored)
}

impl Graph {
    /// EV applied to the edge set: an `add` puts its edge in, a `del` takes it out. Nodes follow in [`Graph::settle`], so
    /// a replay holds the live edges only, never a name that went.
    fn apply(&mut self, ev: &Event) {
        if ev.add {
            self.edges.insert(ev.edge.clone());
        } else {
            self.edges.remove(&ev.edge);
        }
    }

    /// The end of a replay: a node stays only while an edge names it.
    fn settle(&mut self) {
        self.nodes = self
            .edges
            .iter()
            .flat_map(|e| [&e.from, &e.to])
            .map(|n| (n.clone(), kind_of(n)))
            .collect();
    }
}

/// The graph after replaying EVENTS (oldest first) up to and including AT.
pub fn at(events: &[Event], at: u64) -> Graph {
    let mut g = Graph::default();
    for ev in events.iter().filter(|e| e.at <= at) {
        g.apply(ev);
    }
    g.settle();
    g
}

/// How many events a replay for a user's question reads at most ([`at_db`]): it runs on the store thread, which every
/// write waits for, so a replay that long is refused instead of held.
pub const REPLAY_MAX_ROWS: u64 = 1_000_000;

fn kind_of(node: &str) -> Kind {
    let head = node.split(':').next().unwrap_or("");
    [
        Kind::Runner,
        Kind::Slot,
        Kind::Job,
        Kind::Stage,
        Kind::Reservation,
        Kind::Lease,
        Kind::Cache,
        Kind::Image,
        Kind::Artifact,
        Kind::DiskItem,
        Kind::Waiter,
    ]
    .into_iter()
    .find(|k| k.name() == head)
    .unwrap_or(Kind::Waiter)
}

/// The wait chain of JOB: each step in words, to the root ("waits for memory: ... reserves 8000 MiB until ..."). A job
/// that waits on nothing says so; a cycle stops at the job it came back to.
pub fn why(g: &Graph, job: &str) -> Vec<String> {
    let mut out = vec![];
    let mut at_job = node(Kind::Job, job);
    let mut seen: BTreeSet<String> = BTreeSet::new();
    loop {
        if !seen.insert(at_job.clone()) {
            out.push(format!("{at_job}: a cycle, back where it began"));
            break;
        }
        let Some(e) = g.out(&at_job).find(|e| e.rel == Rel::WaitsFor) else {
            // the end of the chain: what the last job does
            match g.out(&at_job).find(|e| e.rel == Rel::RunsIn) {
                Some(r) => out.push(format!("{at_job}: runs {}", r.note)),
                None if out.is_empty() => out.push(format!("{at_job}: waits for nothing")),
                None => {}
            }
            break;
        };
        let target = &e.to;
        let words = match kind_of(target) {
            Kind::Reservation => {
                let held = g
                    .into(target)
                    .find(|h| h.rel == Rel::Holds)
                    .map_or(String::new(), |h| {
                        format!(": {} reserves {}", h.from, h.note)
                    });
                format!("waits for memory{held} ({})", e.note)
            }
            Kind::Lease => {
                let held = g
                    .into(target)
                    .find(|h| h.rel == Rel::Holds)
                    .map_or(String::new(), |h| format!(": held by {}", h.from));
                format!("waits for {target}{held} ({})", e.note)
            }
            Kind::Job => format!("waits for {target} ({})", e.note),
            _ => format!("waits for {} ({})", target, e.note),
        };
        out.push(format!("{at_job}: {words}"));
        // the chain goes on through a job, or through the job that holds the reservation or lease
        let next = match kind_of(target) {
            Kind::Job => Some(target.clone()),
            Kind::Reservation | Kind::Lease => g
                .into(target)
                .find(|h| h.rel == Rel::Holds)
                .map(|h| h.from.clone()),
            _ => None,
        };
        match next {
            Some(n) => at_job = n,
            None => break,
        }
    }
    out
}

/// Who holds or uses ITEM (a node id or a bare name, matched at the end of any node id): `holder -rel-> item (note)`.
pub fn uses(g: &Graph, item: &str) -> Vec<String> {
    let matches = |n: &str| n == item || n.rsplit_once(':').is_some_and(|(_, name)| name == item);
    g.edges
        .iter()
        .filter(|e| {
            matches!(e.rel, Rel::Holds | Rel::Uses | Rel::StoredOn | Rel::RunsIn) && matches(&e.to)
        })
        .map(|e| {
            if e.note.is_empty() {
                format!("{} {} {}", e.from, e.rel.name(), e.to)
            } else {
                format!("{} {} {} ({})", e.from, e.rel.name(), e.to, e.note)
            }
        })
        .collect()
}

/// Writes EVENTS to `graph_event`.
pub fn save(c: &urdr::Connection, events: &[Event]) -> Result<(), urdr::Error> {
    for ev in events {
        c.execute(
            "insert into graph_event(at, kind, src, dst, edge, note) values (?1, ?2, ?3, ?4, ?5, ?6)",
            (
                ev.at as i64,
                if ev.add { "add" } else { "del" },
                &ev.edge.from,
                &ev.edge.to,
                ev.edge.rel.name(),
                &ev.edge.note,
            ),
        )?;
    }
    Ok(())
}

/// The graph after the events kept up to and including AT, replayed row by row from `graph_event`: what is held is the
/// live edge set, never the events, so the memory is the graph's, whatever the table's size. MAX_ROWS stops a replay that
/// reads more rows than that (an error naming it); none: no limit (the hub's start, before it serves anyone).
pub fn at_db(c: &urdr::Connection, at: u64, max_rows: Option<u64>) -> Result<Graph, urdr::Error> {
    let mut st = c.prepare(
        "select kind, src, dst, edge, note from graph_event where at <= ?1 order by at, id",
    )?;
    let mut rows = st.query([at.min(i64::MAX as u64) as i64])?;
    let mut g = Graph::default();
    let mut n = 0u64;
    while let Some(r) = rows.next()? {
        n += 1;
        if max_rows.is_some_and(|m| n > m) {
            return Err(urdr::Error::Refused(format!(
                "the graph's events up to then are more than {} rows: ask for a later time",
                max_rows.unwrap_or(0)
            )));
        }
        let rel: String = r.get(3)?;
        let Some(rel) = Rel::parse(&rel) else {
            continue;
        };
        g.apply(&Event {
            at: 0,
            add: r.get::<_, String>(0)? == "add",
            edge: Edge {
                from: r.get(1)?,
                to: r.get(2)?,
                rel,
                note: r.get(4)?,
            },
        });
    }
    g.settle();
    Ok(g)
}

/// How many events one step of a [`Prune`] reads.
pub const PRUNE_ROWS: usize = 10_000;

/// The prune of `graph_event`: the events older than some days (`retention.graph-event-days`) go, and what was true just
/// before the cut stays as `add`s one second before it, so a replay from the oldest event kept is still right.
///
/// It is made of steps, each a short transaction of its caller, because a day can hold millions of events and the writer
/// takes nothing else while one transaction runs. A step reads the next events, oldest first, and removes each one that no
/// later time needs: every `del`, and every `add` that a later event before the cut undoes or repeats. The `add` that is
/// left of an edge keeps its row until the last step, which moves it to one second before the cut. So a replay to any
/// time from the cut on is right after every step, and a prune that stops part way (the hub's stop) is only not done: the
/// next one begins again at the oldest event.
#[derive(Debug)]
pub struct Prune {
    /// Every event before this time is the prune's.
    cut: u64,
    /// How many events it has taken.
    taken: usize,
    /// The last event it has taken (its time and id).
    last: (i64, i64),
    /// The edges that are true after that event, each with the id of its `add`.
    alive: BTreeMap<Edge, i64>,
}

impl Prune {
    pub fn new(now: u64, days: u64) -> Prune {
        Prune {
            cut: now.saturating_sub(days.saturating_mul(24 * 3600)),
            taken: 0,
            last: (i64::MIN, i64::MIN),
            alive: BTreeMap::new(),
        }
    }

    /// How many events before the cut it has taken so far.
    pub fn taken(&self) -> usize {
        self.taken
    }

    /// One step over C, of ROWS events at most, in the caller's transaction. Whether there is more to do.
    pub fn step(&mut self, c: &urdr::Connection, rows: usize) -> Result<bool, urdr::Error> {
        let mut taken = 0;
        let mut more = false;
        let mut gone: Vec<i64> = vec![];
        {
            // one row more than the step takes says whether there is a next step
            let mut st = c.prepare(
                "select at, id, kind, src, dst, edge, note from graph_event \
                 where at < ?1 and (at, id) > (?2, ?3) order by at, id limit ?4",
            )?;
            let limit = i64::try_from(rows).unwrap_or(i64::MAX).saturating_add(1);
            let mut found = st.query((self.cut as i64, self.last.0, self.last.1, limit))?;
            while let Some(r) = found.next()? {
                if taken == rows {
                    more = true;
                    break;
                }
                taken += 1;
                let id: i64 = r.get(1)?;
                self.last = (r.get(0)?, id);
                let Some(rel) = Rel::parse(&r.get::<_, String>(5)?) else {
                    gone.push(id);
                    continue;
                };
                let edge = Edge {
                    from: r.get(3)?,
                    to: r.get(4)?,
                    rel,
                    note: r.get(6)?,
                };
                let before = if r.get::<_, String>(2)? == "add" {
                    self.alive.insert(edge, id)
                } else {
                    gone.push(id);
                    self.alive.remove(&edge)
                };
                gone.extend(before);
            }
        }
        let mut drop_row = c.prepare("delete from graph_event where id = ?1")?;
        for id in gone {
            drop_row.execute([id])?;
        }
        if !more && self.cut > 0 {
            let carried = self.cut as i64 - 1;
            let mut carry =
                c.prepare("update graph_event set at = ?2 where id = ?1 and at <> ?2")?;
            for id in self.alive.values() {
                carry.execute([*id, carried])?;
            }
        }
        self.taken += taken;
        Ok(more)
    }
}

/// A whole [`Prune`] at NOW, step after step: how many events it took.
#[cfg(test)]
pub(super) fn prune(c: &urdr::Connection, now: u64, days: u64) -> Result<usize, urdr::Error> {
    let mut p = Prune::new(now, days);
    while p.step(c, PRUNE_ROWS)? {}
    Ok(p.taken())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running(job: &str, runner: &str, slot: u32, mib: u64, until: u64) -> Running {
        Running {
            job: job.into(),
            stage: Some("nextest".into()),
            runner: runner.into(),
            slot,
            reserve_mib: mib,
            until: Some(until),
        }
    }

    fn waiting(job: &str, on: WaitOn, reason: &str) -> Waiting {
        Waiting {
            job: job.into(),
            stage: None,
            on,
            reason: reason.into(),
        }
    }

    fn facts() -> Facts {
        Facts {
            running: vec![running("a", "desk", 1, 8000, 72_000)],
            waiting: vec![
                waiting(
                    "b",
                    WaitOn::Memory { holder: "a".into() },
                    "needs 6000 MiB of memory; 2000 MiB is free",
                ),
                waiting("c", WaitOn::Job("b".into()), "waits for job b"),
            ],
            uses: vec![
                ("a".into(), Kind::Cache, "cargo-home".into()),
                ("a".into(), Kind::Image, "ci-rust".into()),
            ],
            stored: vec![("cache:cargo-home".into(), "desk".into())],
            evicting: vec![],
        }
    }

    /// [D] pure
    #[test]
    fn a_running_job_has_runs_in_and_holds_edges() {
        let g = build(&facts());
        let a = node(Kind::Job, "a");
        let rels: Vec<(Rel, String)> = g.out(&a).map(|e| (e.rel, e.to.clone())).collect();
        assert!(
            rels.contains(&(Rel::RunsIn, "slot:desk/1".into())),
            "{rels:?}"
        );
        assert!(
            rels.contains(&(Rel::Holds, "reservation:a".into())),
            "{rels:?}"
        );
        let hold = g.out(&a).find(|e| e.rel == Rel::Holds).unwrap();
        assert_eq!(hold.note, "8000 MiB until 72000");
        // the slot is on its runner
        assert!(
            g.out("slot:desk/1")
                .any(|e| e.rel == Rel::StoredOn && e.to == "runner:desk")
        );
    }

    /// [D] pure: a job keeps its slot while other jobs come and go, also over a restart (the graph comes back from its
    /// events); a new job takes the lowest free slot, and a slot on another runner says nothing
    #[test]
    fn a_running_job_keeps_its_slot() {
        let on = |jobs: &[(&str, &str, u32)]| {
            build(&Facts {
                running: jobs
                    .iter()
                    .map(|(j, r, s)| running(j, r, *s, 1000, 9))
                    .collect(),
                ..Default::default()
            })
        };
        let last = on(&[("b", "desk", 1), ("c", "desk", 2), ("d", "desk", 3)]);
        // b ended; e and f are new
        assert_eq!(slots(&last, "desk", &["c", "d"]), [2, 3]);
        assert_eq!(slots(&last, "desk", &["c", "d", "e", "f"]), [2, 3, 1, 4]);
        // a job of a name that sorts first moves no other job
        assert_eq!(slots(&last, "desk", &["a", "b", "c", "d"]), [4, 1, 2, 3]);
        assert_eq!(slots(&Graph::default(), "desk", &["x", "y"]), [1, 2]);
        // after a restart the graph is what its events leave
        let back = at(&diff(&Graph::default(), &last, 5), u64::MAX);
        assert_eq!(slots(&back, "desk", &["c", "d"]), [2, 3]);
        // c moved here from another runner, whose name begins as this one's
        let other = on(&[("c", "desk/2", 7), ("d", "desk", 1)]);
        assert_eq!(slots(&other, "desk", &["c", "d"]), [2, 1]);
    }

    /// [D] pure: the two parts give the events of the whole graph, in the same order, for random changes.
    #[test]
    fn two_parts_give_the_events_of_the_whole() {
        let mut seed = 7u64;
        let mut next = move |n: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) % n
        };
        let mut made = || {
            let mut f = Facts::default();
            for j in 0..next(4) {
                let job = format!("j{j}");
                let runner = format!("r{}", next(2));
                f.running
                    .push(running(&job, &runner, 1 + next(3) as u32, 100 * next(3), 9));
                f.uses.push((job, Kind::Cache, format!("c{}", next(3))));
            }
            for order in 0..next(2) {
                f.evicting
                    .push((format!("order:{order}"), format!("i{}", next(9))));
            }
            for i in 0..next(9) {
                f.stored.push((format!("i{i}"), format!("r{}", next(2))));
            }
            f.stored.sort();
            f.stored.dedup();
            f
        };
        let parts = |f: &Facts| {
            let mut jobs = f.clone();
            jobs.stored.clear();
            let mut stored = Stored::new();
            for (item, runner) in &f.stored {
                stored.entry(runner.clone()).or_default().push(item.clone());
            }
            (build(&jobs), stored)
        };
        for round in 0..500 {
            let (old, new) = (made(), made());
            let (was, is) = (parts(&old), parts(&new));
            let mut events = diff(&was.0, &is.0, 1);
            for runner in ["r0", "r1"] {
                let of = |s: &Stored| s.get(runner).cloned().unwrap_or_default();
                events.extend(stored_diff(runner, &of(&was.1), &of(&is.1), 1));
            }
            in_diff_order(&mut events);
            assert_eq!(events, diff(&build(&old), &build(&new), 1), "{round}");
            assert_eq!(with_stored(&is.0, &is.1), build(&new), "{round}");
            assert_eq!(split(build(&new)), is, "{round}");
        }
    }

    /// [D] pure
    #[test]
    fn a_waiting_job_points_at_what_blocks_it() {
        let g = build(&facts());
        let b: Vec<&Edge> = g.out("job:b").filter(|e| e.rel == Rel::WaitsFor).collect();
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].to, "reservation:a");
        assert!(b[0].note.contains("needs 6000 MiB"));
        let c: Vec<&Edge> = g.out("job:c").filter(|e| e.rel == Rel::WaitsFor).collect();
        assert_eq!(c[0].to, "job:b");
    }

    /// [D] pure
    #[test]
    fn why_follows_the_chain_to_its_root() {
        let g = build(&facts());
        let w = why(&g, "c");
        assert_eq!(w.len(), 3, "{w:?}");
        assert!(w[0].starts_with("job:c: waits for job:b"), "{w:?}");
        assert!(
            w[1].starts_with("job:b: waits for memory: job:a reserves 8000 MiB until 72000"),
            "{w:?}"
        );
        assert!(w[2].starts_with("job:a: runs on desk"), "{w:?}");
        assert_eq!(
            why(&build(&Facts::default()), "z"),
            ["job:z: waits for nothing"]
        );
        // a cycle stops
        let cyc = Facts {
            waiting: vec![
                waiting("x", WaitOn::Job("y".into()), "x"),
                waiting("y", WaitOn::Job("x".into()), "y"),
            ],
            ..Facts::default()
        };
        assert!(why(&build(&cyc), "x").last().unwrap().contains("a cycle"));
    }

    /// [D] pure (Task 39): a job holds the output folder it leases and uses the caches and artifacts it names
    #[test]
    fn a_job_holds_its_leases_and_uses_its_caches() {
        let f = Facts {
            uses: vec![
                ("a".into(), Kind::Lease, "target".into()),
                ("a".into(), Kind::Cache, "cargo-home".into()),
                ("a".into(), Kind::Artifact, "hub-grammars".into()),
            ],
            ..Facts::default()
        };
        let g = build(&f);
        let has = |rel: Rel, to: &str| {
            g.edges
                .iter()
                .any(|e| e.from == "job:a" && e.rel == rel && e.to == to)
        };
        assert!(has(Rel::Holds, "lease:target"), "{g:?}");
        assert!(has(Rel::Uses, "cache:cargo-home"), "{g:?}");
        assert!(has(Rel::Uses, "artifact:hub-grammars"), "{g:?}");
        assert_eq!(uses(&g, "target"), ["job:a holds lease:target"]);
    }

    /// [D] pure
    #[test]
    fn uses_lists_holders_of_a_cache() {
        let g = build(&facts());
        assert_eq!(uses(&g, "cargo-home"), ["job:a uses cache:cargo-home"]);
        assert_eq!(uses(&g, "ci-rust"), ["job:a uses image:ci-rust"]);
        assert!(uses(&g, "reservation:a")[0].contains("holds"));
        assert!(uses(&g, "nothing").is_empty());
    }

    /// [D] pure: replaying the events up to a time gives the graph of that time.
    #[test]
    fn the_graph_at_a_past_time_is_rebuilt_from_events() {
        let t0 = build(&Facts::default());
        let t1 = build(&facts());
        let mut t2f = facts();
        t2f.running.clear();
        t2f.waiting.clear();
        let t2 = build(&t2f);
        let mut events = diff(&t0, &t1, 100);
        events.extend(diff(&t1, &t2, 200));
        assert_eq!(at(&events, 99), t0);
        let then = at(&events, 150);
        assert_eq!(then.edges, t1.edges);
        assert!(
            uses(&then, "slot:desk/1")
                .iter()
                .any(|l| l.contains("job:a runs_in"))
        );
        assert_eq!(at(&events, 250).edges, t2.edges);
        // nothing changed: no event
        assert!(diff(&t2, &t2, 300).is_empty());
    }

    fn db(b: &saman::Blocking, dir: &std::path::Path) -> urdr::Connection {
        let (store, _h) = crate::jobs_db::open(b, dir).unwrap();
        store.shutdown();
        urdr::open_fixture(&dir.join("jobs.db")).unwrap()
    }

    /// [D] a fresh runtime.db: events older than 14 days go, and an edge still true then is carried, so the graph of
    /// any kept time stays right.
    #[test]
    fn graph_events_are_pruned_at_14_days() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let c = db(b, d.path());
            let t0 = build(&Facts::default());
            let t1 = build(&facts());
            let mut t2f = facts();
            t2f.waiting.clear();
            let t2 = build(&t2f);
            let day = 24 * 3600;
            let mut events = diff(&t0, &t1, day);
            events.extend(diff(&t1, &t2, 20 * day));
            save(&c, &events).unwrap();
            assert_eq!(rows(&c), events.len() as i64);
            let now = 16 * day;
            let dropped = prune(&c, now, 14).unwrap();
            assert_eq!(dropped, events.iter().filter(|e| e.at == day).count());
            let oldest: i64 = c
                .query_row("select min(at) from graph_event", [], |r| r.get(0))
                .unwrap();
            assert!(oldest as u64 >= now - 14 * day - 1, "{oldest}");
            // the running job's edges were true at the cut and stay true: the replay still has them
            let later = at_db(&c, 18 * day, None).unwrap();
            assert!(
                later.edges.iter().any(|e| e.rel == Rel::RunsIn),
                "{later:?}"
            );
            // the waiting job's edges ended at day 20, after the cut: gone only after it
            assert!(
                at_db(&c, 19 * day, None)
                    .unwrap()
                    .edges
                    .iter()
                    .any(|e| e.rel == Rel::WaitsFor)
            );
            assert!(
                !at_db(&c, 21 * day, None)
                    .unwrap()
                    .edges
                    .iter()
                    .any(|e| e.rel == Rel::WaitsFor)
            );
        })
        .unwrap();
    }

    /// 60 days of events, one a day, over three edges that come and go: an `add` of an edge that is there, a `del` of one
    /// that is not, and two events of one second are among them.
    fn busy_history() -> Vec<Event> {
        let day = 24 * 3600;
        let mut out = vec![];
        for n in 0..60u64 {
            let edge = Edge {
                from: format!("job:{}", n * 7 % 3),
                to: "slot:desk/1".into(),
                rel: Rel::RunsIn,
                note: String::new(),
            };
            out.push(Event {
                at: n * day,
                add: n % 5 != 3,
                edge: edge.clone(),
            });
            if n % 11 == 0 {
                out.push(Event {
                    at: n * day,
                    add: n % 2 == 0,
                    edge,
                });
            }
        }
        out
    }

    /// [D] a fresh jobs.db: whatever number of steps a prune has made when it stops (the hub's stop, a forced end), the
    /// graph of every kept time is the one it was; a new prune ends the work, and leaves the state before the cut as
    /// `add`s one second before it, once for each edge.
    #[test]
    fn a_prune_that_stops_after_any_step_leaves_every_kept_time_right() {
        saman::entry(|b| {
            let day = 24 * 3600;
            let (now, days) = (60 * day, 14);
            let cut = now - days * day;
            let events = busy_history();
            let times: Vec<u64> = (0..=days).map(|d| cut + d * day).collect();
            let before = events.iter().filter(|e| e.at < cut).count();
            for size in [1usize, 2, 3, 7, 1000] {
                let whole = before.div_ceil(size);
                for stop in 0..=whole {
                    let d = tempfile::tempdir().unwrap();
                    let c = db(b, d.path());
                    save(&c, &events).unwrap();
                    let same = |what: &str| {
                        for t in &times {
                            assert_eq!(
                                at_db(&c, *t, None).unwrap().edges,
                                at(&events, *t).edges,
                                "{what}: {size} rows a step, {stop} steps, at {t}"
                            );
                        }
                    };
                    let mut p = Prune::new(now, days);
                    for n in 0..stop {
                        let seen = p.taken();
                        let more = p.step(&c, size).unwrap();
                        assert!(p.taken() - seen <= size, "a step reads {size} rows at most");
                        assert_eq!(more, n + 1 < whole, "{size} rows a step, step {n}");
                    }
                    same("stopped");
                    let mut p = Prune::new(now, days);
                    while p.step(&c, size).unwrap() {}
                    same("ended");
                    let old: Vec<(i64, String, String)> = c
                        .prepare("select at, kind, src from graph_event where at < ?1 order by src")
                        .unwrap()
                        .query_map([cut as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                        .unwrap()
                        .collect::<Result<_, _>>()
                        .unwrap();
                    let kept: Vec<(i64, String, String)> = at(&events, cut - 1)
                        .edges
                        .iter()
                        .map(|e| (cut as i64 - 1, "add".into(), e.from.clone()))
                        .collect();
                    assert_eq!(old, kept, "{size} rows a step, {stop} steps");
                }
            }
        })
        .unwrap();
    }

    fn rows(c: &urdr::Connection) -> i64 {
        c.query_row("select count(*) from graph_event", [], |r| r.get(0))
            .unwrap()
    }

    /// [D] a table of 200,000 events whose edges came and went holds two live edges: the replay holds those two (its
    /// memory is the graph's, not the table's), and the same replay with a row limit below the table's size is refused,
    /// naming the limit.
    #[test]
    fn a_replay_holds_the_live_edges_never_the_events() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let c = db(b, d.path());
            let edge = |from: &str, to: &str| Edge {
                from: from.into(),
                to: to.into(),
                rel: Rel::Evicts,
                note: String::new(),
            };
            let mut events = vec![];
            for n in 0..100_000u64 {
                let e = edge(&format!("waiter:order:{n}"), "disk:build:old");
                events.push(Event {
                    at: 10 + n,
                    add: true,
                    edge: e.clone(),
                });
                events.push(Event {
                    at: 10 + n,
                    add: false,
                    edge: e,
                });
            }
            for to in ["disk:a", "disk:b"] {
                events.push(Event {
                    at: 200_000,
                    add: true,
                    edge: edge("waiter:order:last", to),
                });
            }
            save(&c, &events).unwrap();
            assert_eq!(rows(&c), 200_002);
            let g = at_db(&c, u64::MAX, None).unwrap();
            assert_eq!(g.edges.len(), 2, "only the live edges are held");
            assert_eq!(g.nodes.len(), 3, "and the nodes they name: {:?}", g.nodes);
            // a time in the middle: the replay stops at it
            assert!(at_db(&c, 5, None).unwrap().edges.is_empty());
            let refused = at_db(&c, u64::MAX, Some(1_000)).unwrap_err();
            assert!(refused.to_string().contains("1000 rows"), "{refused}");
            assert!(at_db(&c, u64::MAX, Some(200_002)).is_ok());
        })
        .unwrap();
    }

    /// [D] pure: a subgraph around a node reaches only as far as the depth.
    #[test]
    fn a_subgraph_stops_at_its_depth() {
        let g = build(&facts());
        let one = g.around("job:c", 1);
        assert!(one.nodes.contains_key("job:b"));
        assert!(!one.nodes.contains_key("reservation:a"));
        let two = g.around("job:c", 2);
        assert!(two.nodes.contains_key("reservation:a"));
    }
}
