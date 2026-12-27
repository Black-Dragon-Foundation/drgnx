//! What the user's deny list keeps out of an answer to an agent, judged with the list in force now, so a record that
//! the list denies does not reach an agent in the time before [`crate::privacy::apply`] retires it. While the user's
//! file has a problem, every record with a tie to a file is kept out. A quote in free text ties nothing.
//!
//! **Only the records that are about to go out are judged**, so the cost follows the size of the answer and not of the
//! store. Nothing of a judgement is kept after its answer: a link or a file under a tied path can move at any time.
//!
//! **A record's ties** are its own paths: its source, a path in its id (the whole of a `file:` id), `data.path`, an
//! imported record's file, `data.paths`, `data.locator` (a research source), `data.sources[].path` (a finding, a
//! decision), `data.test_edits[].path` (a review package) and `data.owns` (a lane) and `data.owned` (a task). A relative path lies under the main
//! checkout of the record's own project, so a removed worktree changes nothing. A record with a relative path and no
//! project root is kept out, and so is a `~` path. A path is judged under every name it can mean
//! ([`crate::checkout::names`]): a file of a linked worktree as the main checkout's file too, and one whose worktree is
//! gone and cannot be told is kept out while the list names a file.
//!
//! A record that names a task, a job or a plan in its `data` takes their ties too, a task the ties of its job's plan: a
//! job's task and its brief are the plan's text.
//!
//! **A tie through another record goes one step**: a comment takes the judgement of the record it is on
//! (`comments_on`), a note of what it is `about`, a memory or a finding of what it `anchors`, a finding of what it
//! `cites` or is a `finding_of`, a run of what it `ran_for`, and what quotes its task (a review package, an implementer's report, a recap, a dead end, a report) of
//! that task. A huddle takes the files of its clash card. One case needs two: a reply (`replies_to`) takes that of its thread's first comment, which takes that of
//! the record. Nothing else is followed.
//!
//! One [`KeptOut`] serves one answer: it counts the records it kept out, so that the answer can say how many are
//! missing. It knows nothing of a record before that record is judged ([`KeptOut::judge`], [`KeptOut::read`]), and
//! until then it keeps it out.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::Value;
use urdr::graph::schema::SENTINEL;

use crate::deny::{DenyList, SharedDeny, Source, paths_of};
use crate::store::{CoordDb, CoordError, Tx};

/// The links a judgement follows from a record to the one whose ties it takes too.
const FOLLOWED: &str = "'comments_on', 'replies_to', 'about', 'anchors', 'cites', \
                        'package_of', 'impl_report_of', 'recap_of', 'dead_end_of', 'report_of', \
                        'finding_of', 'ran_for'";

/// The records an answer must not carry.
#[derive(Default)]
pub struct KeptOut {
    /// What judges; none for the user's own answers, which lack nothing.
    judge: Option<(CoordDb, Arc<DenyList>)>,
    /// The records judged so far: whether each stays out.
    known: Mutex<HashMap<String, bool>>,
    /// The records asked about before they were judged.
    asked: Mutex<BTreeSet<String>>,
    /// The records this answer left out.
    met: Mutex<BTreeSet<String>>,
    /// A first pass of [`KeptOut::read`], whose answer is thrown away: it walks on past a record that is not judged.
    exploring: bool,
}

impl fmt::Debug for KeptOut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeptOut")
            .field("left_out", &self.left_out())
            .finish_non_exhaustive()
    }
}

impl KeptOut {
    /// For the user's own answers: the list is for agents.
    pub fn nothing() -> KeptOut {
        KeptOut::default()
    }

    /// IDS kept out, for a test of a door: the product judges ([`kept_by`]).
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn of(ids: &[&str]) -> KeptOut {
        KeptOut {
            known: Mutex::new(ids.iter().map(|id| ((*id).to_owned(), true)).collect()),
            ..KeptOut::default()
        }
    }

    /// Whether the record ID stays out of the answer. A record that was asked about and stays out is counted.
    pub fn keeps(&self, id: &str) -> bool {
        match saman::lock(&self.known).get(id) {
            Some(true) => {
                saman::lock(&self.met).insert(id.to_owned());
                true
            }
            Some(false) => false,
            None if self.judge.is_none() => false,
            None => {
                saman::lock(&self.asked).insert(id.to_owned());
                !self.exploring
            }
        }
    }

    /// Whether a read that has as many rows as its answer takes may stop. In a pass of [`KeptOut::read`] that has asked
    /// about records, it goes on until it has asked about as many as are judged: each pass takes a larger step, so a
    /// long row of kept-out records costs few passes.
    pub fn may_stop(&self) -> bool {
        let asked = saman::lock(&self.asked).len();
        asked == 0 || asked >= saman::lock(&self.known).len()
    }

    /// Judge the records IDS, which an answer is about to carry: [`KeptOut::keeps`] then answers for them.
    pub async fn judge(&self, ids: Vec<String>) -> Result<(), CoordError> {
        let Some((db, list)) = &self.judge else {
            return Ok(());
        };
        let new: Vec<String> = {
            let known = saman::lock(&self.known);
            ids.into_iter()
                .filter(|id| !known.contains_key(id))
                .collect()
        };
        if new.is_empty() {
            return Ok(());
        }
        let asked = new.clone();
        let records = db.read(move |c| records(c, &asked)).await?;
        let list = list.clone();
        let out = saman::blocking::FS
            .run("records-kept-out", move |b| {
                // records share files: each path is resolved once in this call
                let mut seen: HashMap<(PathBuf, Option<PathBuf>), bool> = HashMap::new();
                records
                    .into_iter()
                    .filter(|(_, paths)| {
                        paths.iter().any(|path| match path {
                            Tied::NoRoot => true,
                            Tied::At(p, home) => *seen
                                .entry((p.clone(), home.clone()))
                                .or_insert_with(|| denied(b, &list, p, home.as_deref())),
                        })
                    })
                    .map(|(id, _)| id)
                    .collect::<BTreeSet<String>>()
            })
            .await
            .map_err(|e| CoordError::Sql(e.to_string()))?;
        let mut known = saman::lock(&self.known);
        for id in new {
            let kept = out.contains(&id);
            known.insert(id, kept);
        }
        Ok(())
    }

    /// The read F of DB for an answer, which asks [`KeptOut::keeps`] of the records it carries. F runs, the records it
    /// asked about are judged, and it runs again, until it asks about none that is not judged: that run is the answer.
    pub async fn read<R: Send + 'static>(
        &self,
        db: &CoordDb,
        f: impl Fn(&Tx, &Arc<KeptOut>) -> Result<R, CoordError> + Send + Sync + 'static,
    ) -> Result<R, CoordError> {
        let f = Arc::new(f);
        loop {
            let pass = Arc::new(KeptOut {
                judge: self.judge.clone(),
                known: Mutex::new(saman::lock(&self.known).clone()),
                exploring: true,
                ..KeptOut::default()
            });
            let (run, its) = (f.clone(), pass.clone());
            let out = db.read(move |c| run(c, &its)).await;
            let asked = std::mem::take(&mut *saman::lock(&pass.asked));
            if asked.is_empty() {
                let met = std::mem::take(&mut *saman::lock(&pass.met));
                saman::lock(&self.met).extend(met);
                return out;
            }
            self.judge(asked.into_iter().collect()).await?;
        }
    }

    /// The records that were judged and may go: what a text made from them comes from.
    pub fn passed(&self) -> Vec<String> {
        saman::lock(&self.known)
            .iter()
            .filter(|(_, out)| !**out)
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// How many records this answer left out so far.
    pub fn left_out(&self) -> usize {
        saman::lock(&self.met).len()
    }

    /// What the answer says of them: how many, never which. `None` when it lacks none.
    pub fn note(&self) -> Option<String> {
        match self.left_out() {
            0 => None,
            1 => Some("1 record is kept out by your deny list".into()),
            n => Some(format!("{n} records are kept out by your deny list")),
        }
    }

    /// TEXT with [`KeptOut::note`] as its last line.
    pub fn noted(&self, mut text: String) -> String {
        if let Some(note) = self.note() {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&note);
        }
        text
    }
}

/// A tie of a record: a path with the main checkout of who names it, or a relative one with nothing to lie under.
enum Tied {
    At(PathBuf, Option<PathBuf>),
    NoRoot,
}

/// Whether LIST keeps the file PATH from agents, under any name it can mean.
fn denied(b: &saman::Blocking, list: &DenyList, path: &Path, home: Option<&Path>) -> bool {
    let (names, all) = crate::checkout::names(b, path, home);
    names
        .iter()
        .any(|p| crate::privacy::path_denied(b, list, p))
        || (!all && list.names_files())
}

/// An entity as the judgement reads it.
struct Row {
    n: i64,
    id: String,
    source: Option<String>,
    data: Value,
    /// The main checkout of its project.
    root: Option<String>,
}

const ROW: &str = "select e.n, e.id, e.source, e.data, json_extract(p.data, '$.path') \
    from entity e left join entity p on p.n = e.project";

fn row(r: &urdr::Row<'_>) -> Result<Row, urdr::SqliteError> {
    let data: String = r.get(3)?;
    Ok(Row {
        n: r.get(0)?,
        id: r.get(1)?,
        source: r.get(2)?,
        data: serde_json::from_str(&data).unwrap_or(Value::Null),
        root: r.get(4)?,
    })
}

/// The ties of each of the records IDS that the store has: its own, and those of the records it takes them from.
fn records(c: &Tx, ids: &[String]) -> Result<Vec<(String, Vec<Tied>)>, CoordError> {
    let ids = serde_json::to_string(ids).map_err(|e| CoordError::Sql(e.to_string()))?;
    let mut own = c.prepare(&format!(
        "{ROW} where e.id in (select value from json_each(?1))"
    ))?;
    let asked = own.query_map([ids], row)?.collect::<Result<Vec<_>, _>>()?;
    let mut next = c.prepare(&format!(
        "{ROW} join link l on l.dst = e.n where l.src = ?1 and l.kind in ({FOLLOWED}) and l.tx_to = ?2"
    ))?;
    let mut thread = c.prepare(&format!(
        "{ROW} join link l on l.dst = e.n where l.src = ?1 and l.kind = 'comments_on' and l.tx_to = ?2"
    ))?;
    let mut out = Vec::with_capacity(asked.len());
    for r in asked {
        let mut tied = all_ties(c, &r)?;
        if r.id.starts_with("huddle:") {
            tied.extend(clash_ties(c, &r.data)?);
        }
        let targets = next
            .query_map((r.n, SENTINEL), row)?
            .collect::<Result<Vec<_>, _>>()?;
        for t in targets {
            tied.extend(all_ties(c, &t)?);
            // the second step of a reply: the record its thread's first comment is on
            if t.id.starts_with("comment:") {
                for on in thread.query_map((t.n, SENTINEL), row)? {
                    tied.extend(all_ties(c, &on?)?);
                }
            }
        }
        out.push((r.id, tied));
    }
    Ok(out)
}

/// The ties of R: its own, and those of what it names in `data`: its task (with that task's job), its job and its plan,
/// whose text a title and a brief are.
fn all_ties(c: &Tx, r: &Row) -> Result<Vec<Tied>, CoordError> {
    let mut tied = ties(r);
    let named = |key: &str| r.data.get(key).and_then(Value::as_str);
    if let Some(task) = named("task") {
        let id = crate::write::tasks::entity_id(task.trim_start_matches("task:"));
        if let Some(task) = by_id(c, &id)? {
            tied.extend(ties(&task));
            if let Some(job) = task.data.get("job").and_then(Value::as_str) {
                tied.extend(job_ties(c, job)?);
            }
        }
    }
    if let Some(job) = named("job") {
        tied.extend(job_ties(c, job)?);
    }
    if let Some(plan) = named("plan") {
        tied.extend(plan_ties(c, plan, r.root.as_deref())?);
    }
    Ok(tied)
}

/// The record with ID, when the store has it.
fn by_id(c: &Tx, id: &str) -> Result<Option<Row>, CoordError> {
    let mut st = c.prepare(&format!("{ROW} where e.id = ?1"))?;
    Ok(st.query_map([id], row)?.next().transpose()?)
}

/// The ties of PLAN, a plan's id or its file (relative: under ROOT).
fn plan_ties(c: &Tx, plan: &str, root: Option<&str>) -> Result<Vec<Tied>, CoordError> {
    Ok(match by_id(c, plan)? {
        Some(record) => ties(&record),
        None => vec![under(Path::new(plan), root)],
    })
}

/// The ties of the plan of JOB.
fn job_ties(c: &Tx, job: &str) -> Result<Vec<Tied>, CoordError> {
    let mut st = c.prepare("select plan, repo from job where id = ?1")?;
    let found = st
        .query_map([job], |j| {
            Ok((
                j.get::<_, Option<String>>(0)?,
                j.get::<_, Option<String>>(1)?,
            ))
        })?
        .next()
        .transpose()?;
    match found {
        Some((Some(plan), repo)) => plan_ties(c, &plan, repo.as_deref()),
        _ => Ok(Vec::new()),
    }
}

/// The files of the clash card that the huddle with DATA is about; none for a huddle that the user started on two
/// sessions. A huddle is the hub's own record, so its files lie under the checkout of the card's task, else of a
/// participant's session.
fn clash_ties(c: &Tx, data: &Value) -> Result<Vec<Tied>, CoordError> {
    let Some(key) = data.get("clash").and_then(Value::as_str) else {
        return Ok(Vec::new());
    };
    let mut cards = c.prepare(
        "select task, data from card where json_extract(data, '$.key') = ?1 order by id desc limit 1",
    )?;
    let card = cards
        .query_map([key], |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, Option<String>>(1)?,
            ))
        })?
        .next()
        .transpose()?;
    let Some((task, card)) = card else {
        return Ok(Vec::new());
    };
    let card: Value = card
        .and_then(|d| serde_json::from_str(&d).ok())
        .unwrap_or(Value::Null);
    let participants = data
        .get("participants")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|sid| format!("session:{sid}"));
    let mut home = c.prepare(
        "select json_extract(p.data, '$.path') from entity e join entity p on p.n = e.project where e.id = ?1",
    )?;
    let mut root = None;
    for id in task
        .map(|t| crate::write::tasks::entity_id(t.trim_start_matches("task:")))
        .into_iter()
        .chain(participants)
    {
        root = home
            .query_map([id], |r| r.get::<_, Option<String>>(0))?
            .next()
            .transpose()?
            .flatten();
        if root.is_some() {
            break;
        }
    }
    Ok(card
        .get("files")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|f| under(Path::new(f), root.as_deref()))
        .collect())
}

/// The record's own ties.
fn ties(r: &Row) -> Vec<Tied> {
    let source = r
        .source
        .as_deref()
        .and_then(Source::parse)
        .unwrap_or(Source::Recorded);
    let mut paths = paths_of(&source, &r.id, &r.data);
    if let Some(file) = r.id.strip_prefix("file:") {
        paths.push(PathBuf::from(file));
    }
    if let Some(all) = r.data.get("paths").and_then(Value::as_str) {
        paths.extend(
            all.split([',', ' ', '\n'])
                .filter(|p| !p.is_empty())
                .map(literal),
        );
    }
    // a lane's `owns`, a task's `owned`
    for key in ["owns", "owned"] {
        if let Some(owns) = r.data.get(key).and_then(Value::as_array) {
            paths.extend(owns.iter().filter_map(Value::as_str).map(literal));
        }
    }
    for list in ["sources", "test_edits"] {
        if let Some(items) = r.data.get(list).and_then(Value::as_array) {
            paths.extend(
                items
                    .iter()
                    .filter_map(|i| i.get("path").and_then(Value::as_str))
                    .map(PathBuf::from),
            );
        }
    }
    if let Some(at) = r.data.get("locator").and_then(Value::as_str)
        && !at.contains("://")
        && at.contains('/')
    {
        paths.push(PathBuf::from(at));
    }
    paths
        .into_iter()
        .map(|p| under(&p, r.root.as_deref()))
        .collect()
}

/// The part of the pattern PATH before its first wildcard: the folder a `dir/**` names.
fn literal(path: &str) -> PathBuf {
    let kept: PathBuf = Path::new(path)
        .components()
        .take_while(|c| {
            !c.as_os_str()
                .to_string_lossy()
                .contains(['*', '?', '[', '{'])
        })
        .collect();
    if kept.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        kept
    }
}

/// PATH as it is judged: itself when absolute, else under ROOT.
fn under(path: &Path, root: Option<&str>) -> Tied {
    if path.is_absolute() {
        return Tied::At(path.to_owned(), root.map(PathBuf::from));
    }
    let home = matches!(path.components().next(), Some(Component::Normal(first)) if first == "~");
    match root {
        Some(root) if !home => Tied::At(Path::new(root).join(path), Some(root.into())),
        _ => Tied::NoRoot,
    }
}

/// The judgement of one answer from DB, with LIST.
pub fn kept_by(db: &CoordDb, list: Arc<DenyList>) -> KeptOut {
    KeptOut {
        judge: Some((db.clone(), list)),
        ..KeptOut::default()
    }
}

/// [`kept_by`] the list in force now.
pub async fn kept_out(db: &CoordDb, deny: &SharedDeny) -> Result<KeptOut, CoordError> {
    let list = deny.look().await.door();
    Ok(kept_by(db, list))
}

/// Whether one of the files PATHS (a relative one lies under ROOT) must not go to an agent now.
pub async fn held_paths(deny: &SharedDeny, root: Option<String>, paths: Vec<String>) -> bool {
    if paths.is_empty() {
        return false;
    }
    let list = deny.look().await.door();
    saman::blocking::FS
        .run("files-kept-out", move |b| {
            paths
                .iter()
                .any(|p| match under(Path::new(p), root.as_deref()) {
                    Tied::NoRoot => true,
                    Tied::At(at, home) => denied(b, &list, &at, home.as_deref()),
                })
        })
        .await
        .unwrap_or(true)
}

/// Which of the records IDS must not go to an agent now, by id. A list that cannot be asked keeps out all of them.
pub async fn held_of(db: &CoordDb, deny: &SharedDeny, ids: Vec<String>) -> BTreeSet<String> {
    let kept = match kept_out(db, deny).await {
        Ok(kept) => kept,
        Err(_) => return ids.into_iter().collect(),
    };
    if kept.judge(ids.clone()).await.is_err() {
        return ids.into_iter().collect();
    }
    ids.into_iter().filter(|id| kept.keeps(id)).collect()
}

/// [`held_of`] one record.
pub async fn held(db: &CoordDb, deny: &SharedDeny, id: &str) -> bool {
    !held_of(db, deny, vec![id.to_owned()]).await.is_empty()
}

#[cfg(test)]
mod tests;
