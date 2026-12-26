//! Run records (`docs/develop/records.md`, "Run records"): a merge-gate check that ended and a recording that
//! finished each become one `run` entity in `work.db`, linked (`ran_for`) to the commit and to the plan or task whose
//! worktree it ran in.  The hub writes them (`Class::System`: norn's guard lets no other class write a `run`), and
//! writing one twice adds nothing: the id is a hash of what the run is, and a write that changes nothing makes no tx.
//! `task_read` finds them (`kind: "run"`) and `graph_read` shows them beside their commit.

use norn::recorded::{self, Record};
use norn::store::{CoordDb, CoordError, WTx};
use runstav::methods::runners::{CheckEnded, CheckRole, StageEnded, TestRow, TestVerdict, Verdict};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::path::Path;
use urdr::graph::entity::Home;
use urdr::graph::entity::{self, Changes, Origin};
use urdr::graph::passed::{self, Passed};
use urdr::graph::schema::SENTINEL;
use urdr::graph::{Class, TxMeta, compact::BATCH};

/// Where a run came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunSource {
    Check,
    Recording,
}

impl RunSource {
    fn word(self) -> &'static str {
        match self {
            RunSource::Check => "check",
            RunSource::Recording => "recording",
        }
    }
}

/// One run, as the graph holds it.
#[derive(Clone, Debug, PartialEq)]
pub struct RunRecord {
    pub source: RunSource,
    /// What names it in its source: a check's id, a recording's directory name.
    pub key: String,
    pub title: String,
    pub verdict: Option<String>,
    /// Seconds since the epoch; 0: not known.
    pub started: u64,
    pub ended: Option<u64>,
    /// The project's entity id, when it is in the graph.
    pub project: Option<String>,
    pub tree: Option<String>,
    pub commit: Option<String>,
    pub worktree: Option<String>,
    /// The check's tag: what a mutation's run is told by (`mut:m34`).
    pub tag: Option<String>,
    pub stages: Vec<StageEnded>,
    pub artifacts: Vec<String>,
    pub cost_usd: Option<f64>,
    /// The command that replays it.
    pub replay: Option<String>,
    /// What else its source says of it (a recording's provenance, adapters, providers).
    pub meta: Option<Recording>,
}

fn coord(e: CoordError) -> villa::Error {
    villa::Error::internal(e.to_string())
}

fn hub() -> TxMeta {
    TxMeta::new("hub", Class::System, "records:run")
}

/// The id of the run SOURCE and KEY name: the same run always has it.
fn run_id(source: RunSource, key: &str) -> String {
    use sha2::{Digest, Sha256};
    let sum = Sha256::digest(format!("{}\0{key}", source.word()));
    let hex: String = sum.iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!("run:rec-{hex}")
}

/// A stage as a run keeps it: name, verdict, test counts, duration and its failed tests.
#[derive(Serialize)]
pub struct StageData {
    pub stage: String,
    pub verdict: Verdict,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tests: Option<(u32, u32)>,
    pub duration_s: u64,
    pub machine: String,
    /// The tests that failed; the passed and skipped ones are kept apart, only while a task holds them
    /// ([`passed_of`]).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rows: Vec<TestRow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test_set: Option<String>,
}

/// The `data` of a `run` entity.
#[derive(Serialize)]
pub struct RunData {
    pub source: String,
    pub key: String,
    pub started: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verdict: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tree: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replay: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stages: Vec<StageData>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recording: Option<Recording>,
}

/// What a recording's manifest says of it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Recording {
    pub provenance: Option<String>,
    pub adapters: Option<Vec<Adapter>>,
    pub providers: Option<Vec<String>>,
}

/// One agent adapter a recording saw.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Adapter {
    pub name: Option<String>,
    pub version: Option<String>,
}

fn stage_data(s: &StageEnded) -> StageData {
    StageData {
        stage: s.stage.clone(),
        verdict: s.verdict,
        tests: s.tests,
        duration_s: s.ended.saturating_sub(s.started),
        machine: s.machine.clone(),
        rows: s
            .rows
            .iter()
            .filter(|r| !matches!(r.verdict, TestVerdict::Pass | TestVerdict::Skip))
            .cloned()
            .collect(),
        command: s.command.clone(),
        filter: s.filter.clone(),
        test_set: s.test_set.clone(),
    }
}

/// The passed and skipped tests of STAGES, each with its stage's place.
fn passed_of(stages: &[StageEnded]) -> Vec<Passed> {
    stages
        .iter()
        .enumerate()
        .flat_map(|(at, s)| {
            let stage = i64::try_from(at).unwrap_or(i64::MAX);
            s.rows.iter().filter_map(move |r| {
                let skipped = match r.verdict {
                    TestVerdict::Pass => false,
                    TestVerdict::Skip => true,
                    _ => return None,
                };
                Some(Passed {
                    stage,
                    name: r.name.clone(),
                    skipped,
                })
            })
        })
        .collect()
}

/// The run's `data`.
fn data_of(r: &RunRecord) -> Map<String, Value> {
    let data = RunData {
        source: r.source.word().to_owned(),
        key: r.key.clone(),
        started: r.started,
        verdict: r.verdict.clone(),
        tree: r.tree.clone(),
        commit: r.commit.clone(),
        worktree: r.worktree.clone(),
        tag: r.tag.clone(),
        replay: r.replay.clone(),
        ended: r.ended,
        cost_usd: r.cost_usd,
        stages: r.stages.iter().map(stage_data).collect(),
        artifacts: r.artifacts.clone(),
        recording: r.meta.clone(),
    };
    match serde_json::to_value(data) {
        Ok(Value::Object(m)) => m,
        _ => unreachable!("a struct of plain values is an object"),
    }
}

/// What a run already in the graph keeps over a new write of it: a recording that is gone stays gone, and stages that
/// were compacted away stay away.
fn keep_marks(new: &mut Map<String, Value>, old: &Value) {
    if old.get("replay_gone") == Some(&Value::Bool(true)) {
        new.remove("replay");
        new.insert("replay_gone".into(), Value::Bool(true));
    }
    if old.get("stages_dropped") == Some(&Value::Bool(true)) {
        new.remove("stages");
        new.insert("stages_dropped".into(), Value::Bool(true));
    }
}

/// The live plans and tasks whose worktree is WT (a ledger's branch and worktree, as the importer reads them).
fn named_by(c: &urdr::Connection, wt: &str) -> Result<Vec<i64>, CoordError> {
    let mut st = c.prepare(
        "select n from entity where kind in ('plan', 'task') and retired_tx is null \
         and (json_extract(data, '$.git.worktree') = ?1 or json_extract(data, '$.worktree') = ?1) order by n",
    )?;
    let rows = st.query_map([wt], |r| r.get(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The run R as a live entity with its links: its id.  A run already there with the same fields and links is left
/// alone (no tx).
pub async fn record_run(db: &CoordDb, r: &RunRecord) -> villa::Result<String> {
    let seen = look(db, r).await?;
    write(db, r, seen).await
}

/// What the graph held of a run when it was looked at: the entity, the ends it should link to (with whether each is
/// linked) and its project's `n`.
pub struct Seen {
    old: Option<entity::Ent>,
    ends: Vec<(i64, bool)>,
    project: Option<i64>,
}

/// Look at what the graph has of R.
pub async fn look(db: &CoordDb, r: &RunRecord) -> villa::Result<Seen> {
    let id = run_id(r.source, &r.key);
    let (rid, rr) = (id.clone(), r.clone());
    // what the graph has now, and the ends this run should link to
    let (old, ends): (Option<entity::Ent>, Vec<(i64, bool)>) = db
        .read(move |c| {
            let old = entity::by_id(c, &rid)?;
            let mut ends = Vec::new();
            if let Some(sha) = &rr.commit
                && let Some(e) = entity::by_id(c, &format!("commit:{sha}"))?
                && e.retired_tx.is_none()
            {
                ends.push(e.n);
            }
            if let Some(wt) = &rr.worktree {
                ends.extend(named_by(c, wt)?);
            }
            let ends = ends
                .into_iter()
                .map(|n| {
                    let linked = match &old {
                        Some(o) => c
                            .query_row(
                                "select count(*) from link where src = ?1 and kind = 'ran_for' and dst = ?2 \
                                 and tx_to = ?3",
                                (o.n, n, SENTINEL),
                                |x| x.get::<_, i64>(0),
                            )
                            .map(|k| k > 0),
                        None => Ok(false),
                    };
                    linked.map(|l| (n, l))
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok((old, ends))
        })
        .await
        .map_err(coord)?;
    let project = match &r.project {
        Some(p) => {
            let p = p.clone();
            db.read(move |c| {
                Ok(entity::by_id(c, &p)?
                    .filter(|e| e.retired_tx.is_none())
                    .map(|e| e.n))
            })
            .await
            .map_err(coord)?
        }
        None => None,
    };
    // a run that names no project is of its worktree's
    let project = match (project, &r.worktree) {
        (None, Some(wt)) => worktree_project(db, Path::new(wt)).await?,
        (known, _) => known,
    };
    Ok(Seen { old, ends, project })
}

/// The project of the worktree WT; none for one that is gone (nothing is made for a folder that is not there).
async fn worktree_project(db: &CoordDb, wt: &Path) -> villa::Result<Option<i64>> {
    let at = wt.to_path_buf();
    let there = crate::clock::blocking(move |b| eitri::fs::metadata(b, &at).is_ok())
        .await
        .map_err(|e| villa::Error::internal(e.to_string()))?;
    if !there {
        return Ok(None);
    }
    Ok(norn::project::folder::repo_of(db, wt).await?.map(|f| f.n))
}

/// Write R as it was SEEN (nothing when the graph already holds it): its id.
pub async fn write(db: &CoordDb, r: &RunRecord, seen: Seen) -> villa::Result<String> {
    let id = run_id(r.source, &r.key);
    let Seen { old, ends, project } = seen;
    let mut data = data_of(r);
    if let Some(o) = &old {
        keep_marks(&mut data, &o.data);
    }
    let same = old.as_ref().is_some_and(|o| {
        o.retired_tx.is_none()
            && o.title.as_deref() == Some(r.title.as_str())
            && o.project == project
            && o.data == Value::Object(data.clone())
    });
    if same && ends.iter().all(|(_, linked)| *linked) {
        return Ok(id);
    }
    let (wid, title, ends) = (
        id.clone(),
        r.title.clone(),
        ends.into_iter().map(|(n, _)| n).collect::<Vec<_>>(),
    );
    let kept = passed_of(&r.stages);
    db.write(hub(), move |tx| {
        // the run may have been made since it was looked at (a second delivery of the same end): the writer is
        // serial, so what is there now decides between creating and updating
        let now = entity::by_id(tx.sql(), &wid)?;
        let n = put(tx, &wid, &title, project, data, now.as_ref())?;
        for end in ends {
            recorded::link(tx, n, "ran_for", end, Origin::Recorded, None)?;
        }
        passed::set(tx, n, &kept)?;
        Ok(())
    })
    .await
    .map_err(coord)?;
    Ok(id)
}

/// Create the run ID, or make the one there hold DATA; its `n`.
fn put(
    tx: &mut WTx<'_>,
    id: &str,
    title: &str,
    project: Option<i64>,
    data: Map<String, Value>,
    old: Option<&entity::Ent>,
) -> Result<i64, CoordError> {
    let Some(e) = old else {
        // a run that names no project is of its worktree's folder
        let home = match (project, data.get("worktree").and_then(Value::as_str)) {
            (Some(n), _) => Home::project(n),
            (None, Some(wt)) => norn::project::home_at(tx.sql(), Path::new(wt))?,
            (None, None) => norn::project::home_of_writer(tx),
        };
        return Ok(recorded::create(
            tx,
            Record {
                id: id.into(),
                kind: "run".into(),
                home,
                title: Some(title.into()),
                status: Some("done".into()),
                body: None,
                data: Value::Object(data),
                origin: Origin::Recorded,
                source: None,
            },
        )?
        .n);
    };
    if e.retired_tx.is_some() {
        recorded::unretire(tx, e.n)?;
    }
    // a merge patch keeps keys the new data lacks, so the old data is cleared key by key first
    let mut patch = Map::new();
    if let Some(old) = e.data.as_object() {
        for k in old.keys() {
            patch.insert(k.clone(), Value::Null);
        }
    }
    patch.extend(data);
    recorded::amend(
        tx,
        e.n,
        Changes {
            project: Some(project),
            title: Some(Some(title.into())),
            data_patch: Some(Value::Object(patch)),
            ..Changes::default()
        },
    )?;
    Ok(e.n)
}

/// The run a gate check makes when it ends; an author's check (an agent's or the user's tip) makes none.
pub fn run_of(e: &CheckEnded) -> Option<RunRecord> {
    if e.role != CheckRole::Gate {
        return None;
    }
    let verdict = serde_json::to_value(e.verdict)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))?;
    let what = e.tag.as_deref().unwrap_or(&e.tree);
    Some(RunRecord {
        source: RunSource::Check,
        key: e.check.clone(),
        title: format!("check {what}: {verdict}"),
        verdict: Some(verdict),
        started: e.stages.iter().map(|s| s.started).min().unwrap_or(0),
        ended: e.stages.iter().map(|s| s.ended).max(),
        project: Some(e.project.clone()),
        tree: Some(e.tree.clone()),
        commit: e.commit.clone(),
        worktree: e.worktree.clone(),
        tag: e.tag.clone(),
        stages: e.stages.clone(),
        artifacts: e.artifacts.clone(),
        cost_usd: None,
        replay: None,
        meta: None,
    })
}

/// The run ID with data DATA as a process gate reads it ([`vordr::process::RunView`]): its tree, whether every stage
/// passed, each stage's tests by name, and the mutation it is the run of (a tag `mut:m34`). None for a run with no
/// tree (a recording) or with no stages.
pub fn run_view_of(id: &str, data: &Value, passed: &[Passed]) -> Option<vordr::process::RunView> {
    use forseti::{Row, RowClass};
    use vordr::process::{RunView, StageVerdict, StageView};
    let tree = data.get("tree")?.as_str()?.to_owned();
    let stages: Vec<StageView> = data
        .get("stages")?
        .as_array()?
        .iter()
        .enumerate()
        .filter_map(|(at, s)| {
            let verdict = match s.get("verdict")?.as_str()? {
                "pass" => StageVerdict::Pass,
                "fail" => StageVerdict::Fail,
                "infra" => StageVerdict::Infra,
                _ => StageVerdict::Stopped,
            };
            let failed: Vec<Row> = s
                .get("rows")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|r| {
                            let name = r.get("name")?.as_str()?;
                            Some(match r.get("verdict")?.as_str()? {
                                "pass" => Row::pass(name),
                                "skip" => Row::skip(name),
                                "crash" => Row::fail(name, RowClass::Crash),
                                _ => Row::fail(name, RowClass::Assert),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            // the passed and skipped ones are not in the data ([`urdr::graph::passed`])
            let at = i64::try_from(at).ok()?;
            let rows: Vec<Row> = passed
                .iter()
                .filter(|p| p.stage == at)
                .map(|p| {
                    if p.skipped {
                        Row::skip(&p.name)
                    } else {
                        Row::pass(&p.name)
                    }
                })
                .chain(failed)
                .collect();
            let text = |k: &str| s.get(k).and_then(Value::as_str).map(str::to_owned);
            let tests = s.get("tests").and_then(Value::as_array).and_then(|t| {
                Some((
                    u32::try_from(t.first()?.as_u64()?).ok()?,
                    u32::try_from(t.get(1)?.as_u64()?).ok()?,
                ))
            });
            Some(StageView {
                stage: text("stage")?,
                verdict,
                tests,
                rows,
                filter: text("filter"),
                test_set: text("test_set"),
            })
        })
        .collect();
    if stages.is_empty() {
        return None;
    }
    let mutant = data
        .get("tag")
        .and_then(Value::as_str)
        .and_then(|t| t.strip_prefix("mut:"))
        .map(str::to_owned);
    Some(RunView {
        id: id.to_owned(),
        tree,
        pass: stages.iter().all(|s| s.verdict == StageVerdict::Pass),
        stages,
        mutant,
    })
}

/// A callback for `Queue::on_check_ended` that hands each gate check's run to SINK.
pub fn on_check_ended_with(
    sink: impl Fn(RunRecord) + Send + Sync + 'static,
) -> impl Fn(&CheckEnded) + Send + Sync + 'static {
    move |e| {
        if let Some(r) = run_of(e) {
            sink(r);
        }
    }
}

/// The callback the hub subscribes: each gate check that ends is written as a run, on its own task.
pub fn on_check_ended(db: CoordDb) -> impl Fn(&CheckEnded) + Send + Sync + 'static {
    on_check_ended_with(move |r| {
        let db = db.clone();
        crate::clock::spawn("records:run", async move {
            if let Err(e) = take(&db, &r).await {
                tracing::warn!("a check's run record was not written: {e}");
            }
        });
    })
}

/// The end E of a check is taken: a gate check's is in the graph as a run when this answers. The same end again writes
/// nothing.
pub async fn take_end(db: &CoordDb, e: &CheckEnded) -> villa::Result<()> {
    match run_of(e) {
        Some(r) => take(db, &r).await,
        None => Ok(()),
    }
}

/// Writes R, then the process gates that it meets.
async fn take(db: &CoordDb, r: &RunRecord) -> villa::Result<()> {
    let id = record_run(db, r).await?;
    super::process_gates::refresh_linked(db, &id)
        .await
        .map_err(coord)
}

/// The run a finished recording in DIR makes, from its manifest M; none while the recording is incomplete.  A manifest
/// of another format or a newer version is refused (the caller logs it and goes on).
pub fn from_manifest(dir: &Path, m: &Value) -> villa::Result<Option<RunRecord>> {
    runstav::recording::check_manifest(m)?;
    if m.get("status").and_then(Value::as_str) != Some("complete") {
        return Ok(None);
    }
    let key = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| villa::Error::invalid("a recording's folder has no name"))?;
    let at = |k: &str| {
        m.get(k)
            .and_then(Value::as_str)
            .and_then(stund::parse_rfc3339)
    };
    let started = at("started")
        .ok_or_else(|| villa::Error::invalid(format!("the manifest of {key} has no start time")))?;
    let spend = m.get("spend").filter(|s| !s.is_null());
    let cost_usd = spend
        .and_then(|s| s.get("usd").or_else(|| s.get("cost_usd")))
        .and_then(Value::as_f64);
    Ok(Some(RunRecord {
        source: RunSource::Recording,
        title: format!("recording {key}: complete"),
        key,
        verdict: Some("complete".into()),
        started,
        ended: at("ended"),
        project: None,
        tree: None,
        commit: m
            .get("drgnx_commit")
            .and_then(Value::as_str)
            .map(str::to_owned),
        worktree: None,
        tag: None,
        stages: Vec::new(),
        artifacts: Vec::new(),
        cost_usd,
        replay: Some(format!("DRGNX_REPLAY={} ratatoskr serve", dir.display())),
        meta: Some(recording_of(m)?),
    }))
}

/// The manifest M's provenance, adapters and providers.
fn recording_of(m: &Value) -> villa::Result<Recording> {
    serde_json::from_value(m.clone())
        .map_err(|e| villa::Error::invalid(format!("a recording's manifest: {e}")))
}

/// The recording KEY's folder is gone: its run stays, with its replay marked gone.  True when it changed.
pub async fn mark_gone(db: &CoordDb, key: &str) -> villa::Result<bool> {
    let id = run_id(RunSource::Recording, key);
    // read first: a write with nothing to do would still add a tx
    let rid = id.clone();
    let todo = db
        .read(move |c| {
            Ok(entity::by_id(c, &rid)?.is_some_and(|e| {
                e.retired_tx.is_none() && e.data.get("replay_gone") != Some(&Value::Bool(true))
            }))
        })
        .await
        .map_err(coord)?;
    if !todo {
        return Ok(false);
    }
    db.write(hub(), move |tx| {
        let Some(e) = entity::by_id(tx.sql(), &id)? else {
            return Ok(false);
        };
        recorded::mark(tx, e.n, json!({"replay": null, "replay_gone": true}))?;
        Ok(true)
    })
    .await
    .map_err(coord)
}

/// Drop the stages of the runs that ended more than OLDER_THAN_DAYS days ago (the run, its verdict and its links
/// stay), in batches of [`BATCH`] runs, one writer request each; how many runs lost their stages.
pub async fn compact_runs(db: &CoordDb, older_than_days: u32) -> villa::Result<u64> {
    // the names of the passed tests of a run that no open task holds go at once, whatever its age
    if db
        .read(|c| Ok(passed::any_unheld(c)?))
        .await
        .map_err(coord)?
    {
        db.write(hub(), |tx| Ok(passed::drop_unheld(tx)?))
            .await
            .map_err(coord)?;
    }
    let cutoff =
        (crate::clock::wall_secs() as u64).saturating_sub(u64::from(older_than_days) * 86_400);
    let mut done = 0;
    loop {
        // a batch's runs no longer match once their stages are gone, so each pass starts from the top
        let batch: Vec<i64> = db
            .read(move |c| {
                let mut st = c.prepare(
                    "select n from entity where kind = 'run' and retired_tx is null \
                     and json_array_length(json_extract(data, '$.stages')) > 0 \
                     and coalesce(json_extract(data, '$.ended'), json_extract(data, '$.started')) < ?1 \
                     and not exists (select 1 from link l join entity t on t.n = l.dst \
                       where l.src = entity.n and l.kind = 'ran_for' and l.tx_to = ?3 \
                       and t.kind = 'task' and t.retired_tx is null \
                       and coalesce(t.status, '') not in ('done', 'accepted', 'dropped', 'parked', 'superseded')) \
                     order by n limit ?2",
                )?;
                let rows = st.query_map((cutoff as i64, BATCH as i64, SENTINEL), |r| r.get(0))?;
                Ok(rows.collect::<Result<_, _>>()?)
            })
            .await
            .map_err(coord)?;
        if batch.is_empty() {
            return Ok(done);
        }
        let len = batch.len() as u64;
        db.write(hub(), move |tx| {
            for n in batch {
                recorded::mark(tx, n, json!({"stages": null, "stages_dropped": true}))?;
            }
            Ok(())
        })
        .await
        .map_err(coord)?;
        done += len;
    }
}

#[cfg(test)]
mod tests;
