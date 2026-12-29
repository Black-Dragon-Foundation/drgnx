//! What the user's deny list keeps out of an answer to an agent, judged with the list in force now, so a record that
//! the list denies does not reach an agent in the time before [`crate::privacy::apply`] retires it. While the user's
//! file has a problem, every record with a tie to a file is kept out. A quote in free text ties nothing.
//!
//! **Only the records that are about to go out are judged**, so the cost follows the size of the answer and not of the
//! store. Nothing of a judgement is kept after its answer: a link or a file under a tied path can move at any time.
//!
//! **A record's ties** are its own paths: its source, a path in its id (the whole of a `file:` id, the file of a
//! `symbol:` id), `data.path`, an imported record's file, `data.paths`, `data.locator` (a research source),
//! `data.sources[].path` (a finding, a decision), `data.test_edits[].path` (a review package) and `data.owns` (a lane)
//! and `data.owned` (a task). A relative path lies under the main checkout of the record's own project, so a removed
//! worktree changes nothing. A record of the hub itself (one for the whole org) has no project: its relative path lies
//! below the records' folder, and it is judged under every file that it can mean there ([`crate::records_folder`]); it
//! also stays out when the list names, below that folder, a file that ends as it does, because not every checkout is
//! found. A `~/…` path lies below HOME. A record whose path has no such place, or whose records' folder is not certain,
//! is kept out, and the answer says that of it. A path is judged as written and without a line, commit or section
//! suffix ([`crate::checkout::forms`]), a pattern by every file it can mean below its folder, and each under every name
//! it can mean ([`crate::checkout::names`]): a file of a linked worktree as the main checkout's file too, and one whose
//! worktree is gone and cannot be told is kept out while the list names a file.
//!
//! A record that names a task, a job or a plan in its `data` takes their ties too, a task the ties of its job's plan: a
//! job's task and its brief are the plan's text.
//!
//! **A tie through another record goes one step**: a comment takes the judgement of the record it is on
//! (`comments_on`), a note of what it is `about`, a memory or a finding of what it `anchors`, a finding of what it
//! `cites` or is a `finding_of`, a run of what it `ran_for`, and what quotes its task (a review package, an implementer's report, a recap, a dead end, a report) of
//! that task. A huddle takes the files of its clash card. One case needs two: a reply (`replies_to`) takes that of its thread's first comment, which takes that of
//! the record. Nothing else is followed. A `file:` or `symbol:` record is a name that many records share: the record
//! that names it says where its path lies.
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
use crate::records_folder;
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
    /// The records judged so far: why each stays out, none for one that may go.
    known: Mutex<HashMap<String, Option<Why>>>,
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
        let out = |id: &&str| ((*id).to_owned(), Some(Why::Denied));
        KeptOut {
            known: Mutex::new(ids.iter().map(out).collect()),
            ..KeptOut::default()
        }
    }

    /// Whether the record ID stays out of the answer. A record that was asked about and stays out is counted.
    pub fn keeps(&self, id: &str) -> bool {
        match saman::lock(&self.known).get(id) {
            Some(Some(_)) => {
                saman::lock(&self.met).insert(id.to_owned());
                true
            }
            Some(None) => false,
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
        let (records, folders) = db
            .read(move |c| Ok((records(c, &asked)?, records_folder::live(c)?)))
            .await?;
        let list = list.clone();
        let out = saman::blocking::FS
            .run("records-kept-out", move |b| {
                let mut judged = Judged::new(list, folders);
                records
                    .into_iter()
                    .filter_map(|(id, ties)| judged.why(b, &ties).map(|why| (id, why)))
                    .collect::<HashMap<String, Why>>()
            })
            .await
            .map_err(|e| CoordError::Sql(e.to_string()))?;
        let mut known = saman::lock(&self.known);
        for id in new {
            let why = out.get(&id).copied();
            known.insert(id, why);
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
            .filter(|(_, out)| out.is_none())
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// How many records this answer left out so far.
    pub fn left_out(&self) -> usize {
        saman::lock(&self.met).len()
    }

    /// What the answer says of them: how many for each reason, never which. `None` when it lacks none.
    pub fn note(&self) -> Option<String> {
        let met: Vec<String> = saman::lock(&self.met).iter().cloned().collect();
        let known = saman::lock(&self.known);
        let lost = met
            .iter()
            .filter(|id| known.get(*id) == Some(&Some(Why::NoPlace)))
            .count();
        let denied = match met.len() - lost {
            0 => None,
            1 => Some("1 record is kept out by your deny list".to_owned()),
            n => Some(format!("{n} records are kept out by your deny list")),
        };
        let lost = match lost {
            0 => None,
            1 => Some(
                "1 record is kept out because it names a file that has no known place".to_owned(),
            ),
            n => Some(format!(
                "{n} records are kept out because they name files that have no known place"
            )),
        };
        match (denied, lost) {
            (Some(a), Some(b)) => Some(format!("{a}; {b}")),
            (a, b) => a.or(b),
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

/// A tie of a record.
enum Tied {
    /// A path, with the main checkout of who names it.
    At(PathBuf, Option<PathBuf>),
    /// A path below HOME (`~/…`, without the `~`).
    Home(PathBuf),
    /// A path below the records' folder.
    Records(PathBuf),
    /// A relative path with nothing to lie under.
    NoPlace,
}

/// Why a record stays out of an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Why {
    /// The list denies a file of it.
    Denied,
    /// A file of it has no place, so the list cannot judge it.
    NoPlace,
}

/// An entity as the judgement reads it.
struct Row {
    n: i64,
    id: String,
    source: Option<String>,
    data: Value,
    /// The main checkout of its project.
    root: Option<String>,
    /// A record of the hub itself, or one for every project.
    hub: bool,
}

impl Row {
    /// This record as BY names it: in BY's place.
    fn placed_by(&self, by: &Row) -> Row {
        Row {
            n: self.n,
            id: self.id.clone(),
            source: self.source.clone(),
            data: self.data.clone(),
            root: by.root.clone(),
            hub: by.hub,
        }
    }
}

const ROW: &str = "select e.n, e.id, e.source, e.data, json_extract(p.data, '$.path'), e.hub \
    from entity e left join entity p on p.n = e.project";

fn row(r: &urdr::Row<'_>) -> Result<Row, urdr::SqliteError> {
    let data: String = r.get(3)?;
    Ok(Row {
        n: r.get(0)?,
        id: r.get(1)?,
        source: r.get(2)?,
        data: serde_json::from_str(&data).unwrap_or(Value::Null),
        root: r.get(4)?,
        hub: r.get(5)?,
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
            // a `file:` or `symbol:` record is a name that many records share: whoever names it places it, and its
            // own place counts only when it is a project's checkout (never the project of who named it first)
            if (t.id.starts_with("file:") || t.id.starts_with("symbol:"))
                && (r.root.is_some() || r.hub)
            {
                tied.extend(all_ties(c, &t.placed_by(&r))?);
                if t.root.is_none() {
                    continue;
                }
            }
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
        tied.extend(plan_ties(c, plan, r.root.as_deref(), r.hub)?);
    }
    Ok(tied)
}

/// The record with ID, when the store has it.
fn by_id(c: &Tx, id: &str) -> Result<Option<Row>, CoordError> {
    let mut st = c.prepare(&format!("{ROW} where e.id = ?1"))?;
    Ok(st.query_map([id], row)?.next().transpose()?)
}

/// The ties of PLAN, a plan's id or its file (relative: under ROOT, as [`under`] reads it for HUB).
fn plan_ties(c: &Tx, plan: &str, root: Option<&str>, hub: bool) -> Result<Vec<Tied>, CoordError> {
    Ok(match by_id(c, plan)? {
        Some(record) => ties(&record),
        None => vec![under(Path::new(plan), root, hub)],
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
        Some((Some(plan), repo)) => plan_ties(c, &plan, repo.as_deref(), false),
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
        .map(|f| under(Path::new(f), root.as_deref(), false))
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
    if let Some((file, _)) = r.id.strip_prefix("symbol:").and_then(|s| s.split_once('#')) {
        paths.push(PathBuf::from(file));
    }
    if let Some(all) = r.data.get("paths").and_then(Value::as_str) {
        paths.extend(
            all.split([',', ' ', '\n'])
                .filter(|p| !p.is_empty())
                .map(PathBuf::from),
        );
    }
    // a lane's `owns`, a task's `owned`
    for key in ["owns", "owned"] {
        if let Some(owns) = r.data.get(key).and_then(Value::as_array) {
            paths.extend(owns.iter().filter_map(Value::as_str).map(PathBuf::from));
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
        && crate::write::research::names_a_file(at)
    {
        paths.push(PathBuf::from(at));
    }
    paths
        .into_iter()
        .map(|p| under(&p, r.root.as_deref(), r.hub))
        .collect()
}

/// PATH as it is judged: itself when absolute, `~/…` below HOME, else under ROOT. With no root, a relative path of a
/// record of the hub itself (HUB) lies below the records' folder; of any other record it has no place.
fn under(path: &Path, root: Option<&str>, hub: bool) -> Tied {
    if path.is_absolute() {
        return Tied::At(path.to_owned(), root.map(PathBuf::from));
    }
    let mut parts = path.components();
    let first = match parts.next() {
        Some(Component::Normal(first)) => first.to_string_lossy(),
        _ => Default::default(),
    };
    if first == "~" {
        return Tied::Home(parts.as_path().to_owned());
    }
    match root {
        Some(root) => Tied::At(Path::new(root).join(path), Some(root.into())),
        // another user's folder and a variable name no place below the records' folder
        None if hub && !first.starts_with(['~', '$']) => Tied::Records(path.to_owned()),
        None => Tied::NoPlace,
    }
}

/// A records' folder: its path; the checkouts below which a path of it is judged (the repositories directly below it
/// and their linked worktrees outside it; none when the folder cannot be read); whether it is certainly the records'
/// folder; and the resolved places whose entries of the list can mean its files.
type Folder = (PathBuf, Option<Vec<PathBuf>>, bool, Vec<PathBuf>);
type Folders = Vec<Folder>;

/// The judgement of the ties of one call, on a blocking thread.
struct Judged {
    list: Arc<DenyList>,
    /// Listed when the first tie asks for them.
    records: Vec<PathBuf>,
    folders: Option<Folders>,
    /// Records share files: each path is resolved once in this call.
    seen: HashMap<(PathBuf, Option<PathBuf>), bool>,
}

impl Judged {
    fn new(list: Arc<DenyList>, records: Vec<PathBuf>) -> Judged {
        Judged {
            list,
            records,
            folders: None,
            seen: HashMap::new(),
        }
    }

    /// Why a record with the ties TIES stays out; none when it may go. A denied file says more than a lost one.
    fn why(&mut self, b: &saman::Blocking, ties: &[Tied]) -> Option<Why> {
        // while the list cannot be read, that is the reason for every record with a tie, whatever its path says
        if !ties.is_empty() && self.list.closed().is_some() {
            return Some(Why::Denied);
        }
        let mut out = None;
        for tie in ties {
            match self.tie(b, tie) {
                Some(Why::Denied) => return Some(Why::Denied),
                why => out = out.or(why),
            }
        }
        out
    }

    fn tie(&mut self, b: &saman::Blocking, tie: &Tied) -> Option<Why> {
        match tie {
            Tied::At(path, home) => self.denied(b, path, home.as_deref()).then_some(Why::Denied),
            Tied::Home(rest) => match self.list.home().map(|home| home.join(rest)) {
                Some(path) => self.denied(b, &path, None).then_some(Why::Denied),
                None => Some(Why::NoPlace),
            },
            Tied::Records(rel) => self.below(b, rel),
            Tied::NoPlace => Some(Why::NoPlace),
        }
    }

    /// REL, relative to the records' folder: denied when any file that it can mean is, or when the list names a file
    /// below a certain records' folder that ends as REL does.
    fn below(&mut self, b: &saman::Blocking, rel: &Path) -> Option<Why> {
        let records = &self.records;
        let folders = self
            .folders
            .get_or_insert_with(|| records.iter().map(|r| listed(b, r)).collect())
            .clone();
        // no folder that certainly holds the records, or one that cannot be listed: what the path means is not known
        let known = folders.iter().any(|(_, _, certain, _)| *certain)
            && folders
                .iter()
                .all(|(_, checkouts, _, _)| checkouts.is_some());
        let out = (!known).then_some(Why::NoPlace);
        for (folder, checkouts, certain, places) in &folders {
            if *certain && self.named(places, rel) {
                return Some(Why::Denied);
            }
            let checkouts = checkouts.as_deref().unwrap_or_default();
            let Some(files) = records_folder::meanings(folder, checkouts, rel) else {
                return Some(Why::NoPlace);
            };
            for (base, file) in files {
                if self.denied(b, &file, Some(base)) {
                    return Some(Why::Denied);
                }
            }
        }
        out
    }

    /// Whether the list names, at or below one of PLACES, a file that REL can end.
    fn named(&self, places: &[PathBuf], rel: &Path) -> bool {
        crate::checkout::forms(rel).iter().any(|form| {
            let prefix = crate::checkout::pattern_folder(form);
            places.iter().any(|place| match &prefix {
                Some(prefix) => self.list.names_within(place, prefix),
                None => self.list.names_ending(place, form),
            })
        })
    }

    /// Whether the list keeps the file PATH from agents, under any name it can mean: as written and without a suffix
    /// ([`crate::checkout::forms`]), and for a pattern any file below its folder.
    fn denied(&mut self, b: &saman::Blocking, path: &Path, home: Option<&Path>) -> bool {
        let list = &self.list;
        *self
            .seen
            .entry((path.to_owned(), home.map(Path::to_path_buf)))
            .or_insert_with(|| {
                let denies = |path: &Path, pattern: bool| {
                    let (names, all) = crate::checkout::names(b, path, home);
                    names.iter().any(|p| {
                        crate::privacy::path_denied(b, list, p) || (pattern && list.names_below(p))
                    }) || (!all && list.names_files())
                };
                crate::checkout::forms(path)
                    .iter()
                    .any(|form| denies(form, false))
                    || crate::checkout::pattern_folder(path)
                        .is_some_and(|folder| denies(&folder, true))
            })
    }
}

/// The records' folder FOLDER as [`Folders`] holds it. A linked worktree below FOLDER is no checkout of its own here:
/// there can be hundreds, and [`Judged::named`] compares the list's entries below FOLDER with no look at the disk.
fn listed(b: &saman::Blocking, folder: &Path) -> Folder {
    let repos = records_folder::repos(b, folder);
    let certain = repos
        .as_deref()
        .is_some_and(|repos| records_folder::certain(b, folder, repos));
    let resolved = |path: PathBuf| crate::deny::resolve(b, &path).unwrap_or(path);
    let below = resolved(folder.to_owned());
    let checkouts = repos.map(|mut all| {
        let outside: Vec<PathBuf> = std::iter::once(folder)
            .chain(all.iter().map(PathBuf::as_path))
            .flat_map(|repo| records_folder::worktrees(b, repo))
            .map(resolved)
            .filter(|worktree| !worktree.starts_with(&below))
            .collect();
        all.extend(outside);
        all
    });
    // a repository that is a link out of the folder holds its files where it lies, and so do the list's entries
    let mut places: Vec<PathBuf> = checkouts
        .iter()
        .flatten()
        .map(|checkout| resolved(checkout.clone()))
        .filter(|checkout| !checkout.starts_with(&below))
        .collect();
    places.push(below);
    (folder.to_owned(), checkouts, certain, places)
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

/// What the doors say of some records or files at one moment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Said {
    /// These must not go to an agent now.
    pub kept: BTreeSet<String>,
    /// Why `kept` is not the word of the user's list: the list, or the store that says what it is about, could not be asked. A
    /// later question can have another answer. In the words of what failed.
    pub not_now: Option<String>,
}

impl Said {
    /// Nobody could be asked, for the reason WHY: all of IDS are kept.
    pub fn not_now(ids: Vec<String>, why: String) -> Said {
        Said {
            kept: ids.into_iter().collect(),
            not_now: Some(why),
        }
    }

    /// KEPT, after a look that FAILED for a reason or did not. A failed look that keeps nothing is an answer.
    fn after(kept: BTreeSet<String>, failed: Option<&str>) -> Said {
        let not_now = failed
            .filter(|_| !kept.is_empty())
            .map(|why| format!("the deny list cannot be asked: {why}"));
        Said { kept, not_now }
    }
}

/// What the list says now of the files PATHS (a relative one lies under ROOT): all of them are kept when one is.
pub async fn paths_now(deny: &SharedDeny, root: Option<String>, paths: Vec<String>) -> Said {
    if paths.is_empty() {
        return Said::default();
    }
    let looked = deny.look().await;
    let list = looked.door();
    let asked = paths.clone();
    let held = saman::blocking::FS
        .run("files-kept-out", move |b| {
            let ties: Vec<Tied> = asked
                .iter()
                .map(|p| under(Path::new(p), root.as_deref(), false))
                .collect();
            Judged::new(list, Vec::new()).why(b, &ties).is_some()
        })
        .await;
    match held {
        Ok(false) => Said::default(),
        Ok(true) => Said::after(paths.into_iter().collect(), looked.failed()),
        Err(e) => Said::not_now(paths, format!("the files cannot be looked at: {e}")),
    }
}

/// What the list says now of the records IDS, by id.
pub async fn records_now(db: &CoordDb, deny: &SharedDeny, ids: Vec<String>) -> Said {
    let looked = deny.look().await;
    let kept = kept_by(db, looked.door());
    if let Err(e) = kept.judge(ids.clone()).await {
        return Said::not_now(ids, format!("the store of the records cannot be read: {e}"));
    }
    let kept = ids.into_iter().filter(|id| kept.keeps(id)).collect();
    Said::after(kept, looked.failed())
}

/// Which of the records IDS must not go to an agent now, by id. A list or a store that cannot be asked keeps them out.
pub async fn held_of(db: &CoordDb, deny: &SharedDeny, ids: Vec<String>) -> BTreeSet<String> {
    let said = records_now(db, deny, ids).await;
    if let Some(why) = said.not_now {
        tracing::warn!("{} records are kept from an agent: {why}", said.kept.len());
    }
    said.kept
}

/// [`held_of`] one record.
pub async fn held(db: &CoordDb, deny: &SharedDeny, id: &str) -> bool {
    !held_of(db, deny, vec![id.to_owned()]).await.is_empty()
}

#[cfg(test)]
mod tests;
