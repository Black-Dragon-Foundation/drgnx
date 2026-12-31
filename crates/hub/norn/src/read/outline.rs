//! The outline of a project's work (`tasks/outline`): its specs, plans and tasks as one tree with their sums, whole or
//! only what the names of a change on the bus touched.  Sums and `can_claim` are calculated at each read and never
//! stored.  A reader that applies each answer by `ids` to its copy has the same rows as a new whole read.
//!
//! The parent of a task is the oldest live `parent_of` into it, of a plan the spec it `derives` from.  A circle that is
//! in the store already is cut at one place for the sums, and each row still names its parent.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use runstav::methods::tasks::{
    BelowSum, Holder, OutlineAnswer, OutlineKind, OutlineRow, StepSum, TypeCount,
};
use runstav::page::{Page, page_lazy};
use runstav::types::Capped;
use serde_json::Value;
use urdr::Connection;
use urdr::graph::entity::{self, Ent};
use urdr::graph::schema::SENTINEL;

use crate::lifecycle::task::{claim_sql, holds_sql};
use crate::tracker::{CLOSED, is_parsed, tree};

/// How long a done task stays in the outline when the reader names no time.
pub const RECENT_S: f64 = 7.0 * 86_400.0;

/// What to read.
pub struct Ask {
    pub project: i64,
    /// Only what these names of the bus touched; none: the whole outline.
    pub ids: Option<Vec<String>>,
    /// Done tasks are in the outline when they were done at this time or later.
    pub closed_since: f64,
    /// Every task, closed ones too.
    pub all: bool,
    /// Only rows after this `n`.
    pub after: i64,
    /// At most this many rows, and one more so that a page knows that more follow.
    pub limit: usize,
}

/// What was read: the rows by `n` ascending.
pub struct Read {
    pub version: u64,
    pub rows: Vec<(i64, OutlineRow)>,
    /// With `ids`: what was touched and is not in the outline.
    pub gone: Vec<String>,
    pub types: Option<Vec<TypeCount>>,
}

/// The page of [`read`] as the wire's answer.  A read by `ids` that one answer does not hold says `whole`.
pub fn answer(
    conn: &Connection,
    ask: Ask,
    page: &Page,
    scope: &str,
    now: f64,
) -> Result<Result<OutlineAnswer, runstav::wire::Error>, urdr::SqliteError> {
    let by_ids = ask.ids.is_some();
    let r = read(conn, &ask, now)?;
    let mut out = OutlineAnswer {
        version: r.version,
        ..OutlineAnswer::default()
    };
    let (rows, info) = match page_lazy(r.rows, page, scope) {
        Ok(p) => p,
        Err(e) => return Ok(Err(e)),
    };
    let (gone, left) = Capped::new(r.gone);
    if by_ids && (info.next.is_some() || left > 0) {
        out.whole = true;
        return Ok(Ok(out));
    }
    out.rows = Capped::new(rows).0;
    out.gone = gone;
    out.types = r.types.map(|t| Capped::new(t).0);
    out.next = info.next;
    Ok(Ok(out))
}

struct Node {
    id: String,
    kind: OutlineKind,
    status: String,
    /// When it was done; 0 for a task that is not done.
    done_at: f64,
    parent: Option<i64>,
    /// The parent for the sums: [`Node::parent`], except where a circle was cut.
    up: Option<i64>,
    /// Its direct parts.
    parts: u64,
    below: BelowSum,
    /// Whether it, or something below it, is in the outline.
    listed: bool,
}

fn closed(status: &str) -> bool {
    CLOSED.contains(&status)
}

fn done(status: &str) -> bool {
    status == "done" || status == "accepted"
}

/// The tree of PROJECT, with each sum.
fn load(conn: &Connection, ask: &Ask) -> Result<BTreeMap<i64, Node>, urdr::SqliteError> {
    let mut stmt = conn.prepare(
        "select e.n, e.id, e.kind, coalesce(e.status, ''), case when e.status in ('done', 'accepted') then \
         coalesce((select at from tx where id = coalesce(json_extract(e.field_tx, '$.status'), e.created_tx)), 0) \
         else 0 end from entity e where e.kind in ('task', 'plan', 'spec') and e.retired_tx is null and e.project = ?1",
    )?;
    let mut nodes: BTreeMap<i64, Node> = stmt
        .query_map([ask.project], |r| {
            let kind: String = r.get(2)?;
            Ok((
                r.get(0)?,
                Node {
                    id: r.get(1)?,
                    kind: match kind.as_str() {
                        "spec" => OutlineKind::Spec,
                        "plan" => OutlineKind::Plan,
                        _ => OutlineKind::Task,
                    },
                    status: r.get(3)?,
                    done_at: r.get(4)?,
                    parent: None,
                    up: None,
                    parts: 0,
                    below: BelowSum::default(),
                    listed: false,
                },
            ))
        })?
        .collect::<Result<_, _>>()?;
    let mut stmt = conn.prepare(
        "select src, kind, dst from link where kind in ('parent_of', 'derives') and tx_to = ?1 order by id",
    )?;
    let links: Vec<(i64, String, i64)> = stmt
        .query_map([SENTINEL], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    for (src, kind, dst) in links {
        let (child, parent) = if kind == "derives" {
            (src, dst)
        } else {
            (dst, src)
        };
        let Some(over) = nodes.get(&parent).map(|p| p.kind) else {
            continue;
        };
        let Some(node) = nodes.get_mut(&child) else {
            continue;
        };
        let fits = match kind.as_str() {
            "derives" => node.kind == OutlineKind::Plan && over == OutlineKind::Spec,
            _ => node.kind == OutlineKind::Task && over != OutlineKind::Spec,
        };
        if fits && node.parent.is_none() {
            node.parent = Some(parent);
            node.up = Some(parent);
            if let Some(p) = nodes.get_mut(&parent) {
                p.parts += 1;
            }
        }
    }
    cut_circles(&mut nodes);
    sum(&mut nodes, ask);
    Ok(nodes)
}

/// Cut each circle of parents at one link, for the sums.
fn cut_circles(nodes: &mut BTreeMap<i64, Node>) {
    let mut walked: HashSet<i64> = HashSet::new();
    let all: Vec<i64> = nodes.keys().copied().collect();
    for start in all {
        let mut path = Vec::new();
        let mut here = HashSet::new();
        let mut at = start;
        while !walked.contains(&at) && here.insert(at) {
            path.push(at);
            match nodes.get(&at).and_then(|n| n.up) {
                Some(up) => at = up,
                None => break,
            }
        }
        // the walk came back into its own path: the last one of the path closes the circle
        if let Some(last) = path.last()
            && let Some(node) = nodes.get_mut(last)
            && node.up.is_some_and(|u| here.contains(&u))
        {
            node.up = None;
        }
        walked.extend(path);
    }
}

/// Each node's sum and whether it is listed, from the leaves up.
fn sum(nodes: &mut BTreeMap<i64, Node>, ask: &Ask) {
    let mut waiting: HashMap<i64, usize> = HashMap::new();
    for node in nodes.values() {
        if let Some(up) = node.up {
            *waiting.entry(up).or_default() += 1;
        }
    }
    let mut ready: Vec<i64> = nodes
        .keys()
        .copied()
        .filter(|n| !waiting.contains_key(n))
        .collect();
    while let Some(n) = ready.pop() {
        let Some(node) = nodes.get_mut(&n) else {
            continue;
        };
        let own = node.kind == OutlineKind::Task
            && (ask.all
                || !closed(&node.status)
                || (done(&node.status) && node.done_at >= ask.closed_since));
        node.listed |= own || (ask.all && node.kind != OutlineKind::Task);
        let (listed, up) = (node.listed, node.up);
        // what it gives to the sum above: its parts' sum, or itself when it has none
        let mut gives = node.below;
        if node.parts == 0 && node.kind == OutlineKind::Task {
            match node.status.as_str() {
                s if done(s) => (gives.done, gives.all) = (1, 1),
                "dropped" | "superseded" => {}
                "parked" => gives.aside = 1,
                _ => gives.all = 1,
            }
        }
        let Some(up) = up else { continue };
        if let Some(p) = nodes.get_mut(&up) {
            p.below.done += gives.done;
            p.below.all += gives.all;
            p.below.aside += gives.aside;
            p.listed |= listed;
        }
        if let Some(left) = waiting.get_mut(&up) {
            *left -= 1;
            if *left == 0 {
                ready.push(up);
            }
        }
    }
}

/// What the names of a change touched: the entities (by `n`), and the names that no entity has.
fn touched(
    conn: &Connection,
    names: &[String],
) -> Result<(BTreeSet<i64>, BTreeSet<String>), urdr::SqliteError> {
    let (mut ns, mut lost) = (BTreeSet::new(), BTreeSet::new());
    let mut link = conn.prepare("select src, kind, dst from link where id = ?1")?;
    for name in names {
        if let Some(id) = name.strip_prefix("row:link:") {
            let Ok(id) = id.parse::<i64>() else { continue };
            let ends: Option<(i64, String, i64)> = crate::tracker::opt(
                link.query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))),
            )?;
            // an ended link is still in the table: a move gives the old parent and the new one
            if let Some((src, kind, dst)) = ends
                && matches!(kind.as_str(), "parent_of" | "blocks" | "derives")
            {
                ns.extend([src, dst]);
            }
        } else if ["task:", "plan:", "spec:"]
            .iter()
            .any(|k| name.starts_with(k))
        {
            match entity::by_id(conn, name)? {
                Some(e) => _ = ns.insert(e.n),
                None => _ = lost.insert(name.clone()),
            }
        } else if name.starts_with("merge:")
            && let Some(m) = entity::by_id(conn, name)?
        {
            let carried = m.data.get("tasks").and_then(Value::as_array);
            for id in carried.into_iter().flatten().filter_map(Value::as_str) {
                ns.extend(entity::by_id(conn, id)?.map(|e| e.n));
            }
        }
    }
    Ok((ns, lost))
}

/// The far ends of the live links of KIND at N: from N (OUT), or into it.
fn ends(conn: &Connection, n: i64, kind: &str, out: bool) -> Result<Vec<i64>, urdr::SqliteError> {
    let (near, far) = if out { ("src", "dst") } else { ("dst", "src") };
    let mut stmt = conn.prepare(&format!(
        "select {far} from link where {near} = ?1 and kind = ?2 and tx_to = ?3"
    ))?;
    stmt.query_map((n, kind, SENTINEL), |r| r.get(0))?.collect()
}

/// SEEDS, the tasks that they block (their `can_claim` changes and nobody writes them), and all above each.
fn affected(
    conn: &Connection,
    nodes: &BTreeMap<i64, Node>,
    mut seeds: BTreeSet<i64>,
) -> Result<BTreeSet<i64>, urdr::SqliteError> {
    for n in seeds.clone() {
        seeds.extend(ends(conn, n, "blocks", true)?);
    }
    // one that left: its parts lost their parent, and its parent a part
    for n in seeds.clone() {
        if !nodes.contains_key(&n) {
            seeds.extend(ends(conn, n, "parent_of", true)?);
            seeds.extend(ends(conn, n, "parent_of", false)?);
        }
    }
    let mut out = BTreeSet::new();
    for n in seeds {
        let mut at = Some(n);
        while let Some(n) = at
            && out.insert(n)
        {
            at = nodes.get(&n).and_then(|x| x.parent);
        }
    }
    Ok(out)
}

/// The outline of ASK at NOW.
pub fn read(conn: &Connection, ask: &Ask, now: f64) -> Result<Read, urdr::SqliteError> {
    // first: a version older than the rows makes the reader read again, never keep an old row
    let version: i64 = conn.query_row("select coalesce(max(id), 0) from tx", [], |r| r.get(0))?;
    let mut out = Read {
        version: u64::try_from(version).unwrap_or(0),
        rows: Vec::new(),
        gone: Vec::new(),
        types: None,
    };
    let seeds = match &ask.ids {
        Some(names) => {
            let (seeds, lost) = touched(conn, names)?;
            out.gone.extend(lost);
            if seeds.is_empty() {
                return Ok(out);
            }
            Some(seeds)
        }
        None => None,
    };
    let nodes = load(conn, ask)?;
    let listed = |n: &i64| nodes.get(n).is_some_and(|x| x.listed);
    let wanted: Vec<i64> = match seeds {
        Some(seeds) => {
            let mut rows = Vec::new();
            for n in affected(conn, &nodes, seeds)? {
                if listed(&n) {
                    rows.push(n);
                } else if let Some(e) = entity::by_n(conn, n)?
                    && matches!(e.kind.as_str(), "task" | "plan" | "spec")
                {
                    out.gone.push(e.id);
                }
            }
            rows
        }
        None => nodes.keys().copied().filter(listed).collect(),
    };
    let claim = claimable(conn, ask.project, now)?;
    let waits = waits(conn, ask.project)?;
    let page = wanted
        .into_iter()
        .filter(|n| *n > ask.after)
        .take(ask.limit.saturating_add(1));
    for n in page {
        let (Some(node), Some(e)) = (nodes.get(&n), entity::by_n(conn, n)?) else {
            continue;
        };
        let parent = node
            .parent
            .and_then(|p| nodes.get(&p))
            .map(|p| p.id.clone());
        let row = OutlineRow {
            id: node.id.clone(),
            kind: node.kind,
            parent,
            title: e.title.clone().unwrap_or_default(),
            word: tree::type_of(&e).map(str::to_owned),
            state: node.status.clone(),
            can_claim: claim.contains(&n),
            parts: node.parts,
            waits_for: Capped::new(waits.get(&n).cloned().unwrap_or_default()).0,
            priority: e.priority,
            labels: Capped::new(labels(&e)).0,
            holder: holder(conn, &e, now)?,
            ver: e.ver,
            below: node.below,
            steps: steps(&e),
            from_file: is_parsed(&e) && node.kind == OutlineKind::Task,
        };
        out.rows.push((n, row));
    }
    out.types = Some(types(conn, ask.project)?);
    Ok(out)
}

/// The tasks of PROJECT that a claim takes at NOW.
fn claimable(conn: &Connection, project: i64, now: f64) -> Result<HashSet<i64>, urdr::SqliteError> {
    let mut stmt = conn.prepare(&format!(
        "select e.n from entity e where e.project = ?2 and {}",
        claim_sql()
    ))?;
    stmt.query_map((now, project), |r| r.get(0))?.collect()
}

/// For each open task of PROJECT that is held back: by which.
fn waits(conn: &Connection, project: i64) -> Result<HashMap<i64, Vec<String>>, urdr::SqliteError> {
    let mut stmt = conn.prepare(&format!(
        "select l.dst, b.id from link l join entity b on b.n = l.src join entity e on e.n = l.dst \
         where e.project = ?1 and e.kind = 'task' and e.retired_tx is null \
         and coalesce(e.status, '') not in ('done', 'dropped', 'accepted', 'parked', 'superseded') and {} \
         order by l.id",
        holds_sql()
    ))?;
    let mut out: HashMap<i64, Vec<String>> = HashMap::new();
    for row in stmt.query_map([project], |r| Ok((r.get(0)?, r.get(1)?)))? {
        let (dst, blocker) = row?;
        out.entry(dst).or_default().push(blocker);
    }
    Ok(out)
}

fn types(conn: &Connection, project: i64) -> Result<Vec<TypeCount>, urdr::SqliteError> {
    let mut stmt = conn.prepare(
        "select json_extract(data, '$.type') as word, count(*) from entity \
         where kind = 'task' and retired_tx is null and project = ?1 and word is not null \
         group by word order by count(*) desc, word",
    )?;
    stmt.query_map([project], |r| {
        let tasks: i64 = r.get(1)?;
        Ok(TypeCount {
            word: r.get(0)?,
            tasks: u64::try_from(tasks).unwrap_or(0),
        })
    })?
    .collect()
}

fn labels(e: &Ent) -> Vec<String> {
    let all = e.data.get("labels").and_then(Value::as_array);
    all.into_iter()
        .flatten()
        .filter_map(|l| l.as_str().map(str::to_owned))
        .collect()
}

/// The steps that a plan wrote into the task's data.
fn steps(e: &Ent) -> Option<StepSum> {
    let all = e.data.get("steps")?.as_array().filter(|s| !s.is_empty())?;
    let done = all.iter().filter(|s| s["done"] == true).count();
    Some(StepSum {
        done: done as u64,
        all: all.len() as u64,
    })
}

fn holder(conn: &Connection, e: &Ent, now: f64) -> Result<Option<Holder>, urdr::SqliteError> {
    let live = e.lease.until.is_some_and(|u| u > now);
    let Some(id) = e
        .lease
        .holder
        .clone()
        .filter(|_| live)
        .or(e.assignee.clone())
    else {
        return Ok(None);
    };
    let (kind, name) = if let Some(sid) = id.strip_prefix("agent:") {
        let session = entity::by_id(conn, &format!("session:{sid}"))?;
        (
            "agent",
            session
                .and_then(|s| s.title)
                .unwrap_or_else(|| sid.to_owned()),
        )
    } else if let Some(name) = id.strip_prefix("ext:") {
        ("outside-agent", name.to_owned())
    } else {
        (if id == "user" { "user" } else { "unknown" }, id.clone())
    };
    Ok(Some(Holder {
        kind: kind.to_owned(),
        id,
        name,
    }))
}

/// The outline against a simple model: a copy built from the names of each change is a new whole outline.
#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use proptest::prelude::*;
    use runstav::methods::tasks::{OutlineKind, OutlineRow};
    use serde_json::{Value, json};
    use urdr::Connection;
    use urdr::graph::entity::{self, EntityNew, Home, Origin};
    use urdr::graph::link;
    use urdr::graph::{Class, Tx, TxMeta};

    use super::*;
    use crate::store::tests::db7;
    use crate::tracker::tests::{Fx, create, ok};
    use crate::tracker::{TaskAnswer, TaskOp, tree};

    fn meta() -> TxMeta {
        TxMeta::new("hub", Class::System, "test")
    }

    fn now() -> f64 {
        stund::wall()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64())
    }

    /// An entity in project P with STATUS and DATA, as an importer or a plan makes it: its `n`.
    fn raw(fx: &mut Fx, p: i64, id: &str, status: &str, origin: Origin, data: Value) -> i64 {
        let (id, status) = (id.to_owned(), status.to_owned());
        fx.write(meta(), move |tx| {
            let kind = id.split(':').next().unwrap_or("task").to_owned();
            Ok(entity::create(
                tx,
                EntityNew {
                    title: Some(format!("The {id}")),
                    id,
                    kind,
                    home: Home::found(Some(p), "a fixture"),
                    status: Some(status),
                    body: Some("secret text".into()),
                    priority: None,
                    assignee: None,
                    data,
                    origin,
                    source: None,
                },
            )?
            .n)
        })
    }

    /// A link that no check saw, as an importer or an older hub makes one; a refused one changes nothing.
    fn raw_link(fx: &mut Fx, src: i64, kind: &'static str, dst: i64, data: Option<Value>) {
        fx.write(meta(), move |tx| {
            drop(link::add(tx, src, kind, dst, data, Origin::Recorded, None));
            Ok(())
        });
    }

    fn ask(project: i64, ids: Option<Vec<String>>, closed_since: f64, all: bool) -> Ask {
        Ask {
            project,
            ids,
            closed_since,
            all,
            after: 0,
            limit: usize::MAX,
        }
    }

    fn get(c: &Connection, ask: &Ask) -> Read {
        read(c, ask, now()).unwrap()
    }

    fn rows(r: Read) -> BTreeMap<String, OutlineRow> {
        r.rows.into_iter().map(|(_, r)| (r.id.clone(), r)).collect()
    }

    /// The whole outline of project alpha with what was done since ever.
    fn whole(fx: &Fx) -> BTreeMap<String, OutlineRow> {
        rows(get(&fx.c, &ask(fx.a, None, 0.0, false)))
    }

    fn some(fx: &Fx, ids: &[&str]) -> Read {
        let ids = ids.iter().map(|i| (*i).to_owned()).collect();
        get(&fx.c, &ask(fx.a, Some(ids), 0.0, false))
    }

    fn last_tx(c: &Connection) -> i64 {
        c.query_row("select coalesce(max(id), 0) from tx", [], |r| r.get(0))
            .unwrap()
    }

    /// The names that the bus gives for what was written after tx AFTER.
    fn names_since(c: &Connection, after: i64) -> Vec<String> {
        let mut out = Vec::new();
        let mut stmt = c
            .prepare(
                "select id from entity where updated_tx > ?1 or created_tx > ?1 or retired_tx > ?1",
            )
            .unwrap();
        out.extend(
            stmt.query_map([after], |r| r.get::<_, String>(0))
                .unwrap()
                .map(Result::unwrap),
        );
        let mut stmt = c
            .prepare("select id from link where tx_from > ?1 or (tx_to > ?1 and tx_to <> ?2)")
            .unwrap();
        out.extend(
            stmt.query_map((after, SENTINEL), |r| r.get::<_, i64>(0))
                .unwrap()
                .map(|id| format!("row:link:{}", id.unwrap())),
        );
        out
    }

    fn row_link(c: &Connection, src: i64, kind: &str, dst: i64) -> String {
        let id: i64 = c
            .query_row(
                "select id from link where src = ?1 and kind = ?2 and dst = ?3 order by id desc limit 1",
                (src, kind, dst),
                |r| r.get(0),
            )
            .unwrap();
        format!("row:link:{id}")
    }

    fn set_status(fx: &mut Fx, id: &str, status: &str) {
        let user = fx.user(fx.a);
        let item = tree::SetItem {
            id: id.into(),
            ver: fx.ver(id),
            status: Some(status.into()),
            ..tree::SetItem::default()
        };
        drop(fx.run(&user, TaskOp::Set { items: vec![item] }));
    }

    /// STATUS with no check, as an importer writes it.
    fn raw_status(fx: &mut Fx, id: &str, status: &str) {
        let n = fx.n(id);
        fx.write(meta(), |tx| {
            let changes = entity::Changes {
                status: Some(Some(status.into())),
                ..Default::default()
            };
            entity::update(tx, n, None, changes)?;
            Ok(())
        });
    }

    fn move_to(fx: &mut Fx, id: &str, parent: Option<&str>) {
        let user = fx.user(fx.a);
        let moves = vec![tree::MoveOne {
            id: id.into(),
            parent: parent.map(str::to_owned),
            from: None,
        }];
        drop(fx.run(&user, TaskOp::Move { moves }));
    }

    fn under(title: &str, parent: Option<String>) -> TaskOp {
        let mut op = create(title);
        if let TaskOp::Create { parent: p, .. } = &mut op {
            *p = parent;
        }
        op
    }

    fn child(fx: &mut Fx, parent: &str, title: &str) -> String {
        let user = fx.user(fx.a);
        match ok(fx.run(&user, under(title, Some(parent.to_owned())))) {
            TaskAnswer::Done { id, .. } => id,
            other => panic!("{other:?}"),
        }
    }

    fn task(fx: &mut Fx, title: &str) -> String {
        let user = fx.user(fx.a);
        fx.task(&user, title)
    }

    /// A spec, its plan, a task of a job and one of a file below the plan: the two tasks' ids.
    fn records(fx: &mut Fx) -> Vec<String> {
        let a = fx.a;
        let spec = raw(fx, a, "spec:s", "open", Origin::Recorded, json!({}));
        let plan = raw(fx, a, "plan:p", "open", Origin::Recorded, json!({}));
        raw_link(fx, plan, "derives", spec, None);
        let data = json!({"job": "J"});
        let job = raw(fx, a, "task:J#1", "open", Origin::Recorded, data);
        let data = json!({"records": {"mirror": true}, "steps": [{"done": true}, {"done": false}]});
        let file = raw(fx, a, "task:rec-f-1", "open", Origin::Imported, data);
        raw_link(fx, plan, "parent_of", job, None);
        raw_link(fx, plan, "parent_of", file, None);
        vec!["task:J#1".into(), "task:rec-f-1".into()]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]

        /// States, blockers, waits for a merge that lands, moves, links, lease ends, new and retired tasks: after
        /// each, the copy that applied the answer by ids is a new whole outline, and `can_claim` is what a claim
        /// accepts.
        #[test]
        fn a_copy_built_from_ids_is_equal_to_a_new_outline_after_each_random_change(
            acts in proptest::collection::vec((0..10u8, 0..64usize, 0..64usize, 0..6usize), 1..30),
            recent in any::<bool>(),
            all in any::<bool>(),
        ) {
            let mut fx = Fx::new();
            let a = fx.a;
            let agent = fx.agent("s1");
            let mut tasks = records(&mut fx);
            for i in 0..4 {
                let id = task(&mut fx, &format!("{i}"));
                tasks.push(id);
            }
            let since = if recent { 0.0 } else { f64::MAX };
            let mut copy = rows(get(&fx.c, &ask(a, None, since, all)));
            let mut merges = 0;
            for (act, x, y, z) in acts {
                let after = last_tx(&fx.c);
                let (x, y) = (tasks[x % tasks.len()].clone(), tasks[y % tasks.len()].clone());
                let (nx, ny) = (fx.n(&x), fx.n(&y));
                let user = fx.user(a);
                match act {
                    0 => {
                        let op = under("new", (z > 2).then(|| x.clone()));
                        if let Ok(TaskAnswer::Done { id, .. }) = fx.run(&user, op) {
                            tasks.push(id);
                        }
                    }
                    1 => move_to(&mut fx, &x, (x != y).then_some(y.as_str())),
                    2 => {
                        drop(fx.run(&user, TaskOp::Link { src: x, kind: "blocks".into(), dst: y }));
                    }
                    3 => {
                        drop(fx.run(&user, TaskOp::Unlink { src: x, kind: "blocks".into(), dst: y }));
                    }
                    4 => {
                        drop(fx.run(&agent, TaskOp::Claim { id: x }));
                    }
                    5 => set_status(&mut fx, &x, ["done", "open", "dropped", "parked", "in-review", "accepted"][z]),
                    6 => fx.expire(&x),
                    7 => {
                        // X blocks Y until a merge carries it, and then that merge lands
                        if x != y {
                            raw_link(&mut fx, nx, "blocks", ny, Some(json!({"wait": "landed"})));
                        }
                        merges += 1;
                        let status = if z > 1 { "landed" } else { "open" };
                        let data = json!({"tasks": [x]});
                        raw(&mut fx, a, &format!("merge:{merges}"), status, Origin::Recorded, data);
                    }
                    8 => {
                        drop(fx.run(&user, TaskOp::Link { src: x, kind: "parent_of".into(), dst: y }));
                    }
                    _ => fx.write(meta(), |tx| {
                        drop(entity::retire(tx, nx));
                        Ok(())
                    }),
                }
                tasks.retain(|t| fx.ent(t).retired_tx.is_none());
                prop_assume!(!tasks.is_empty());
                let names = names_since(&fx.c, after);
                let part = get(&fx.c, &ask(a, Some(names), since, all));
                for id in &part.gone {
                    copy.remove(id);
                }
                copy.extend(rows(part));
                let fresh = rows(get(&fx.c, &ask(a, None, since, all)));
                prop_assert_eq!(&copy, &fresh, "after act {}", act);
                for r in fresh.values().filter(|r| r.kind == OutlineKind::Task) {
                    // a claim in a tx that is not kept
                    let user = fx.user(a);
                    let mut probe = Tx::for_test(
                        &mut fx.c,
                        user.tx_meta("probe"),
                        crate::scope::testkit::guard(),
                    );
                    let took = crate::tracker::ops::claim(&mut probe, &user, &r.id);
                    prop_assert_eq!(took.is_ok(), r.can_claim, "{}: {:?}", r.id, took);
                }
            }
        }

        /// On random trees: each sum is what a simple walk counts.
        #[test]
        fn the_sums_are_a_simple_count(
            parts in proptest::collection::vec((0..64usize, 0..5usize), 1..40),
        ) {
            let mut fx = Fx::new();
            let a = fx.a;
            let mut tasks: Vec<i64> = Vec::new();
            for (i, (up, status)) in parts.into_iter().enumerate() {
                let status = ["open", "done", "dropped", "parked", "accepted"][status];
                let n = raw(&mut fx, a, &format!("task:r{i}"), status, Origin::Recorded, json!({}));
                if up < tasks.len() {
                    raw_link(&mut fx, tasks[up], "parent_of", n, None);
                }
                tasks.push(n);
            }
            let all = rows(get(&fx.c, &ask(a, None, 0.0, true)));
            for n in tasks {
                let id = entity::by_n(&fx.c, n).unwrap().unwrap().id;
                let (done, count) = tree::below(&fx.c, n).unwrap();
                prop_assert_eq!((all[&id].below.done, all[&id].below.all), (done, count), "{}", id);
            }
        }
    }

    #[test]
    fn a_closed_blocker_gives_the_tasks_that_it_blocked() {
        let mut fx = Fx::new();
        let (first, then) = (task(&mut fx, "first"), task(&mut fx, "then"));
        let user = fx.user(fx.a);
        fx.link(&user, &first, "blocks", &then);
        assert_eq!(whole(&fx)[&then].waits_for.to_vec(), vec![first.clone()]);
        assert!(!whole(&fx)[&then].can_claim);
        set_status(&mut fx, &first, "done");
        let got = rows(some(&fx, &[&first]));
        assert!(
            got[&then].can_claim && got[&then].waits_for.is_empty(),
            "{got:?}"
        );
    }

    #[test]
    fn a_link_of_a_note_a_run_or_a_session_gives_no_row_and_walks_no_tree() {
        let mut fx = Fx::new();
        let t = task(&mut fx, "one");
        let a = fx.a;
        let note = raw(&mut fx, a, "note:x", "open", Origin::Recorded, json!({}));
        let n = fx.n(&t);
        raw_link(&mut fx, note, "relates", n, None);
        let link = row_link(&fx.c, note, "relates", n);
        let got = some(&fx, &[&link, "note:x", "run:1", "session:s1"]);
        assert!(got.rows.is_empty() && got.gone.is_empty() && got.types.is_none());
    }

    #[test]
    fn a_moved_task_gives_the_old_and_the_new_parents() {
        let mut fx = Fx::new();
        let (old, new) = (task(&mut fx, "old"), task(&mut fx, "new"));
        let t = child(&mut fx, &old, "moved");
        child(&mut fx, &old, "stays");
        let (from, n) = (fx.n(&old), fx.n(&t));
        let ended = row_link(&fx.c, from, "parent_of", n);
        move_to(&mut fx, &t, Some(&new));
        let new_n = fx.n(&new);
        let made = row_link(&fx.c, new_n, "parent_of", n);
        let got = rows(some(&fx, &[&ended, &made]));
        assert_eq!((got[&old].parts, got[&new].parts), (1, 1), "{got:?}");
        assert_eq!(got[&t].parent.as_deref(), Some(new.as_str()));
    }

    #[test]
    fn a_task_that_left_is_answered_as_gone() {
        let mut fx = Fx::new();
        let t = task(&mut fx, "one");
        set_status(&mut fx, &t, "dropped");
        let got = some(&fx, &[&t, "task:never-was"]);
        assert!(got.rows.is_empty(), "{:?}", got.rows);
        assert!(got.gone.contains(&t) && got.gone.contains(&"task:never-was".to_owned()));
    }

    #[test]
    fn can_claim_is_what_a_claim_accepts() {
        let mut fx = Fx::new();
        let mut tasks = records(&mut fx);
        let free = task(&mut fx, "free");
        tasks.push(free.clone());
        let all = whole(&fx);
        let can: Vec<bool> = tasks.iter().map(|t| all[t].can_claim).collect();
        assert_eq!(can, vec![false, false, true]);
        assert!(all["task:rec-f-1"].from_file && !all[&free].from_file);
        let steps = all["task:rec-f-1"].steps.unwrap();
        assert_eq!((steps.done, steps.all), (1, 2));
        let agent = fx.agent("s1");
        for t in &tasks {
            let took = fx.run(&agent, TaskOp::Claim { id: t.clone() });
            assert_eq!(took.is_ok(), all[t].can_claim, "{t}: {took:?}");
        }
        let held = &whole(&fx)[&free];
        let holder = held.holder.as_ref().unwrap();
        assert_eq!(
            (holder.kind.as_str(), holder.id.as_str()),
            ("agent", "agent:s1")
        );
        assert!(!held.can_claim);
    }

    #[test]
    fn the_sum_counts_only_tasks_with_no_part() {
        let mut fx = Fx::new();
        let top = task(&mut fx, "top");
        let middle = child(&mut fx, &top, "middle");
        for status in ["done", "open", "parked", "dropped", "superseded"] {
            let t = child(&mut fx, &middle, status);
            raw_status(&mut fx, &t, status);
        }
        let sum = whole(&fx)[&top].below;
        assert_eq!((sum.done, sum.all, sum.aside), (1, 2, 1));
    }

    #[test]
    fn a_closed_parent_with_an_open_part_is_in_the_open_outline() {
        let mut fx = Fx::new();
        let top = task(&mut fx, "top");
        let part = child(&mut fx, &top, "part");
        raw_status(&mut fx, &top, "dropped");
        let open = rows(get(&fx.c, &ask(fx.a, None, f64::MAX, false)));
        assert!(
            open.contains_key(&top) && open.contains_key(&part),
            "{open:?}"
        );
        set_status(&mut fx, &part, "dropped");
        assert!(rows(get(&fx.c, &ask(fx.a, None, f64::MAX, false))).is_empty());
    }

    #[test]
    fn a_circle_or_a_second_parent_gives_each_task_once() {
        let mut fx = Fx::new();
        let a = fx.a;
        let [x, y, z] = ["task:x", "task:y", "task:z"]
            .map(|i| raw(&mut fx, a, i, "open", Origin::Recorded, json!({})));
        raw_link(&mut fx, x, "parent_of", y, None);
        raw_link(&mut fx, y, "parent_of", x, None);
        raw_link(&mut fx, x, "parent_of", z, None);
        raw_link(&mut fx, y, "parent_of", z, None);
        let got = get(&fx.c, &ask(a, None, 0.0, false));
        assert_eq!(got.rows.len(), 3);
        let got = rows(got);
        assert_eq!(got["task:z"].parent.as_deref(), Some("task:x"));
        assert_eq!(got["task:x"].parent.as_deref(), Some("task:y"));
        assert_eq!(got["task:y"].parent.as_deref(), Some("task:x"));
        assert_eq!(some(&fx, &["task:z"]).rows.len(), 3);
    }

    #[test]
    fn the_rows_have_no_text_and_no_acceptance() {
        let mut fx = Fx::new();
        let a = fx.a;
        let data = json!({"acceptance": "secret proof", "type": "bug"});
        raw(&mut fx, a, "task:t", "open", Origin::Recorded, data);
        let got = get(&fx.c, &ask(a, None, 0.0, false));
        let types = got.types.as_ref().unwrap();
        assert_eq!((types[0].word.as_str(), types[0].tasks), ("bug", 1));
        let text = serde_json::to_string(&got.rows[0].1).unwrap();
        assert!(!text.contains("secret"), "{text}");
    }

    #[test]
    fn an_ended_lease_is_a_change_on_the_bus_and_the_row_can_be_claimed() {
        let mut fx = Fx::new();
        let t = task(&mut fx, "one");
        let agent = fx.agent("s1");
        fx.claim(&agent, &t);
        assert!(!whole(&fx)[&t].can_claim);
        let after = last_tx(&fx.c);
        fx.expire(&t);
        let names = names_since(&fx.c, after);
        assert!(names.contains(&t), "{names:?}");
        let ids: Vec<&str> = names.iter().map(String::as_str).collect();
        assert!(rows(some(&fx, &ids))[&t].can_claim);
    }

    /// A store of 10,000 tasks of which 1,000 are open: below ONE root a chain 200 deep with the rest under it, or
    /// 500 small trees.  The project, a task deep in it, and the name of a link of a note.
    fn made(c: &mut Connection, one_root: bool) -> (i64, String, String) {
        fn node(tx: &mut Tx<'_>, id: String, kind: &str, p: Option<i64>, status: &str) -> i64 {
            entity::create(
                tx,
                EntityNew {
                    title: Some(format!(
                        "A task with a title of the usual length, number {id}"
                    )),
                    id,
                    kind: kind.into(),
                    home: Home::found(p, "a fixture"),
                    status: Some(status.into()),
                    body: None,
                    priority: None,
                    assignee: None,
                    data: json!({"type": "feature", "labels": ["ui"]}),
                    origin: Origin::Recorded,
                    source: None,
                },
            )
            .unwrap()
            .n
        }
        fn add(tx: &mut Tx<'_>, src: i64, kind: &str, dst: i64) {
            link::add(tx, src, kind, dst, None, Origin::Recorded, None).unwrap();
        }
        let mut tx = Tx::for_test(c, meta(), crate::scope::testkit::guard());
        let p = node(&mut tx, "project:made".into(), "project", None, "open");
        let heads = if one_root { 200 } else { 500 };
        let mut tops: Vec<i64> = Vec::new();
        for i in 0..heads {
            let n = node(&mut tx, format!("task:h{i}"), "task", Some(p), "open");
            if one_root && let Some(up) = tops.last() {
                add(&mut tx, *up, "parent_of", n);
            }
            tops.push(n);
        }
        for i in 0..10_000 - heads {
            let status = if i < 1000 - heads { "open" } else { "done" };
            let n = node(&mut tx, format!("task:l{i}"), "task", Some(p), status);
            add(&mut tx, tops[i % heads], "parent_of", n);
        }
        let note = node(&mut tx, "note:x".into(), "note", Some(p), "open");
        add(&mut tx, note, "relates", tops[0]);
        tx.commit_for_test().unwrap();
        let link = row_link(c, note, "relates", tops[0]);
        (p, format!("task:h{}", heads - 1), link)
    }

    /// The middle time of nine reads with their JSON, in milliseconds, and the bytes.
    fn timed(c: &Connection, project: i64, ids: Option<Vec<String>>) -> (f64, usize) {
        let mut times = Vec::new();
        let mut bytes = 0;
        for _ in 0..9 {
            let start = stund::Instant::now();
            let got = get(c, &ask(project, ids.clone(), f64::MAX, false));
            let rows: Vec<&OutlineRow> = got.rows.iter().map(|(_, r)| r).collect();
            bytes = serde_json::to_vec(&rows).unwrap().len();
            times.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        times.sort_by(f64::total_cmp);
        (times[4], bytes)
    }

    #[test]
    fn ten_thousand_tasks_with_a_thousand_open_are_under_one_mebibyte() {
        for one_root in [true, false] {
            let mut c = db7();
            let (p, _, _) = made(&mut c, one_root);
            let got = get(&c, &ask(p, None, f64::MAX, false));
            assert_eq!(got.rows.len(), 1000, "one root: {one_root}");
            let rows: Vec<&OutlineRow> = got.rows.iter().map(|(_, r)| r).collect();
            let bytes = serde_json::to_vec(&rows).unwrap().len();
            assert!(bytes < 1 << 20, "{bytes}");
        }
    }

    #[test]
    #[ignore = "timing: the outline of a made store of 10,000 tasks"]
    fn timing_of_the_outline() {
        let (mut said, mut held) = (String::new(), true);
        for one_root in [true, false] {
            let mut c = db7();
            let (p, deep, note) = made(&mut c, one_root);
            let whole = timed(&c, p, None);
            let one = timed(&c, p, Some(vec![deep]));
            let link = timed(&c, p, Some(vec![note]));
            said.push_str(&format!(
                "outline, one root {one_root}: open {:.1} ms {} B; ids of one task {:.1} ms; a note's link {:.3} ms\n",
                whole.0, whole.1, one.0, link.0
            ));
            held &= whole.0 <= 50.0 && one.0 <= 50.0 && link.0 <= 1.0;
        }
        assert!(held, "{said}");
    }
}
