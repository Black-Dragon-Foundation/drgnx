//! Plans in the graph and what decisions did (Task 21): `plans/get`, `plans/write` (under `graph.change` for an
//! agent's `plan_write`), `reports/get`, and `decisions/effects` (a decision's commits and the later hunks that
//! overlap its lines, computed from git and labelled `computed`); commits linked to the decisions their session
//! recorded since the branch's previous commit; the fallback `drgnx-report` block.
//!
//! A plan in the graph is a `plan` entity whose tasks are `task` entities under it (`parent_of`), each with
//! `data.{number, model, interfaces, steps, role, profile, body}`; a task waits on the tasks that `block` it.  Git runs
//! in blocking tasks (never on the tick).

use crate::coord::{Writer, fail};
use crate::dispatch::Caller;
use crate::host::Host;
use crate::runner::plan::{self, Plan};
use crate::runner::{internal, invalid, now};
use norn::recorded::{self, Record};
use norn::store::{CoordDb, CoordError, Tx, WTx};
use runstav::methods::plans::{
    AcceptParams, Accepted, ByPlan, CheckRun, DecisionRef, Effects, EffectsParams, Hunk,
    PLAN_DEFAULT_LIMIT, PLAN_MAX_LIMIT, PlanStep, PlanTask, PlanView, PlanWritten,
    REPORTS_DEFAULT_LIMIT, REPORTS_MAX_LIMIT, Report, ReportSubmit, Reports, ReportsParams, TaskId,
    WriteParams,
};
use runstav::page::{Page, page_vec};
use runstav::registry::Class;
use runstav::wire::{Error, ErrorCode};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use urdr::graph::entity::Home;
use urdr::graph::entity::{self, Changes, Ent, Origin};
use urdr::graph::schema::SENTINEL;

fn refuse(msg: impl ToString) -> Error {
    Error::new(ErrorCode::NotAllowed, msg.to_string())
}

// ---- who may reach what -----------------------------------------------------------------------------------------

/// What a caller may reach in the graph.  The user and the hub reach everything; an agent reaches its own project's
/// records only (its session's project: the plan run's, else the one its folder is in), so a worker in project A
/// can neither read nor change project B's plans, reports or proposals (a record of no project is its job's: only that job's sessions and their manager reach it).
#[derive(Clone, Debug, PartialEq)]
pub enum Scope {
    Anyone,
    Project {
        /// The project entity id (none: the session's folder is in no project).
        id: Option<String>,
        /// The project's git top-level (none: not known).
        root: Option<PathBuf>,
        /// The jobs whose records the caller may reach: its own job, and its workers' jobs for a manager.
        jobs: Vec<String>,
        /// The sessions whose records the caller may reach: itself and its workers.
        sessions: Vec<String>,
    },
}

impl Scope {
    /// Whether a record of PROJECT (an entity id) is the caller's.
    pub fn allows_project(&self, project: Option<&str>) -> Result<(), CoordError> {
        match self {
            // a record of no project (a job's tasks, which the hub writes) is nobody's in particular
            Scope::Project { id, .. } if project.is_some() && id.as_deref() != project => Err(CoordError::Refused(
                "that belongs to another project: an agent reaches its own project's records only".into(),
            )),
            _ => Ok(()),
        }
    }

    /// Whether the record E is the caller's: of its project; or, with no project, a job task (or a report on one)
    /// of one of its jobs; or else written by one of its sessions.  Nothing else is an agent's to read or change.
    pub fn allows_ent(&self, conn: &Tx, e: &Ent) -> Result<(), CoordError> {
        let Scope::Project { jobs, sessions, .. } = self else {
            return Ok(());
        };
        if let Some(n) = e.project {
            let owner = live(conn, n)?.map(|p| p.id);
            return self.allows_project(owner.as_deref());
        }
        // a piece of a records file (imported or written through `records/write`: no project) is the project's whose
        // root holds the file
        if let Some(file) = e
            .data
            .get("records")
            .and_then(|r| r.get("file"))
            .and_then(Value::as_str)
        {
            return self.allows_path(Path::new(file));
        }
        let mut job = str_of(e, "job");
        if job.is_none() && e.kind == "report" {
            for t in dsts(conn, e.n, "report_of")? {
                job = job.or(live(conn, t)?.and_then(|t| str_of(&t, "job")));
            }
        }
        let mine = match job {
            Some(j) => jobs.contains(&j),
            None => {
                let by: Option<String> = conn
                    .query_row(
                        "select session from tx where id = ?1",
                        [e.created_tx],
                        |r| r.get(0),
                    )
                    .unwrap_or(None);
                by.is_some_and(|s| {
                    sessions
                        .iter()
                        .any(|m| s == *m || s == format!("session:{m}"))
                })
            }
        };
        if mine {
            Ok(())
        } else {
            Err(CoordError::Refused(
                "that belongs to another job or run: an agent reaches its own records only".into(),
            ))
        }
    }

    /// Whether PATH (a file a record is about) lies in the caller's project.
    pub fn allows_path(&self, path: &Path) -> Result<(), CoordError> {
        match self {
            Scope::Project { root, .. } if !root.as_deref().is_some_and(|r| path.starts_with(r)) => {
                Err(CoordError::Refused(
                    "that is about a file outside your project: an agent reaches its own project's records only"
                        .into(),
                ))
            }
            _ => Ok(()),
        }
    }
}

/// The scope of session SID.
pub async fn scope_of_session(f: &dyn Host, sid: &str) -> Result<Scope, Error> {
    let me = f.agents().find(sid)?;
    let cwd = me.cwd().to_path_buf();
    let mut jobs: Vec<String> = me.job_id().map(str::to_owned).into_iter().collect();
    let mut sessions = vec![sid.to_owned()];
    for s in f.agents().live_sessions() {
        if s.parent() == Some(sid) {
            sessions.push(s.id().to_owned());
            jobs.extend(s.job_id().map(str::to_owned));
        }
    }
    let found = crate::graph::project_of(&f.writer().db, &cwd)
        .await
        .map_err(internal)?;
    let from_run = f.runs().scope_of(sid).and_then(|(_, project)| project);
    Ok(Scope::Project {
        id: from_run.or_else(|| found.as_ref().map(|p| p.id.clone())),
        root: found.map(|p| p.root),
        jobs,
        sessions,
    })
}

/// The scope of caller C: everything for the user and the hub, the session's project for an agent.
pub async fn scope_of(f: &dyn Host, c: &Caller) -> Result<Scope, Error> {
    if c.class != Class::Agent {
        return Ok(Scope::Anyone);
    }
    match &c.sid {
        Some(sid) if crate::outside::is_ext(sid) => crate::outside::scope_of(f, sid).await,
        Some(sid) => scope_of_session(f, sid).await,
        None => Err(refuse("an agent call without a session reaches no project")),
    }
}

// ---- reading a plan ---------------------------------------------------------------------------------------------

/// A plan as the graph has it, with what the job needs beyond the view.
pub struct Loaded {
    pub view: PlanView,
    /// By task number: the role, the profile and the body a task names.
    roles: BTreeMap<String, String>,
    profiles: BTreeMap<String, String>,
    bodies: BTreeMap<String, String>,
    repo: Option<String>,
}

fn srcs(conn: &Tx, dst: i64, kind: &str) -> Result<Vec<i64>, CoordError> {
    let mut st = conn
        .prepare("select src from link where dst = ?1 and kind = ?2 and tx_to = ?3 order by id")?;
    let rows = st.query_map((dst, kind, SENTINEL), |r| r.get(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn dsts(conn: &Tx, src: i64, kind: &str) -> Result<Vec<i64>, CoordError> {
    let mut st = conn
        .prepare("select dst from link where src = ?1 and kind = ?2 and tx_to = ?3 order by id")?;
    let rows = st.query_map((src, kind, SENTINEL), |r| r.get(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn live(conn: &Tx, n: i64) -> Result<Option<Ent>, CoordError> {
    Ok(entity::by_n(conn, n)?.filter(|e| e.retired_tx.is_none()))
}

pub fn str_of(e: &Ent, key: &str) -> Option<String> {
    e.data.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// The number of the plan task with DATA and BODY.  A record of a file says it in its heading: data made when
/// `Task 0.1` was read as `0` holds `0` until the piece is read again.
pub(crate) fn number_of<'a>(data: &'a Value, body: Option<&'a str>) -> Option<&'a str> {
    data.get("records")
        .and(body)
        .and_then(saga::md::piece_number)
        .or_else(|| data.get("number").and_then(Value::as_str))
}

/// The version of a plan: the latest change to it or to one of its tasks.
fn version(conn: &Tx, plan: i64) -> Result<u64, CoordError> {
    let v: i64 = conn.query_row(
        "select coalesce(max(updated_tx), 0) from entity where n = ?1 or n in \
         (select dst from link where src = ?1 and kind = 'parent_of' and tx_to = ?2)",
        (plan, SENTINEL),
        |r| r.get(0),
    )?;
    Ok(v as u64)
}

pub fn reports_of(conn: &Tx, task: i64) -> Result<Vec<Ent>, CoordError> {
    let mut out = Vec::new();
    for n in srcs(conn, task, "report_of")? {
        out.extend(live(conn, n)?.filter(|e| e.kind == "report"));
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.n));
    Ok(out)
}

pub fn load(conn: &Tx, id: &str) -> Result<Loaded, CoordError> {
    let plan = entity::by_id(conn, id)?
        .filter(|e| e.kind == "plan" && e.retired_tx.is_none())
        .ok_or_else(|| CoordError::Refused(format!("no plan {id}")))?;
    let project = match plan.project {
        Some(p) => live(conn, p)?,
        None => None,
    };
    let mut ents = Vec::new();
    for n in dsts(conn, plan.n, "parent_of")? {
        ents.extend(live(conn, n)?.filter(|e| e.kind == "task"));
    }
    let number =
        |e: &Ent| number_of(&e.data, e.body.as_deref()).map_or_else(|| e.id.clone(), str::to_owned);
    let (mut roles, mut profiles, mut bodies) = (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
    let mut tasks = Vec::new();
    for e in &ents {
        let mut deps = Vec::new();
        for d in srcs(conn, e.n, "blocks")? {
            deps.extend(live(conn, d)?.map(|d| number(&d)));
        }
        let steps = e
            .data
            .get("steps")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|s| PlanStep {
                        done: s.get("done").and_then(Value::as_bool).unwrap_or(false),
                        text: s.get("text").and_then(Value::as_str).unwrap_or("").into(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let reports = reports_of(conn, e.n)?;
        // the latest report that names interfaces (`report.data.interfaces`, the field Task 22's briefs read)
        let report_interfaces = reports
            .iter()
            .find_map(|r| str_of(r, "interfaces").filter(|s| !s.trim().is_empty()));
        for (key, map) in [
            ("role", &mut roles),
            ("profile", &mut profiles),
            ("body", &mut bodies),
        ] {
            if let Some(v) = str_of(e, key) {
                map.insert(number(e), v);
            }
        }
        tasks.push(PlanTask {
            id: e.id.clone(),
            number: number(e),
            title: e.title.clone().unwrap_or_default(),
            status: e.status.clone().unwrap_or_else(|| "open".into()),
            model: str_of(e, "model"),
            deps,
            interfaces: str_of(e, "interfaces"),
            steps,
            reports: reports.iter().map(|r| r.id.clone()).collect(),
            report_interfaces,
        });
    }
    Ok(Loaded {
        view: PlanView {
            id: plan.id.clone(),
            title: plan.title.clone().unwrap_or_default(),
            status: plan.status.clone(),
            project: project.as_ref().map(|p| p.id.clone()),
            version: version(conn, plan.n)?,
            tasks,
            next: None,
            remaining: None,
        },
        roles,
        profiles,
        bodies,
        repo: plan
            .data
            .get("repo")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| project.as_ref().and_then(|p| str_of(p, "path"))),
    })
}

pub async fn plans_get(f: &dyn Host, c: &Caller, p: ByPlan) -> Result<PlanView, Error> {
    let id = p.plan.as_str().to_owned();
    // the cursor is read before the plan: a cursor of another plan is refused first
    let scope_key = format!("plans/get|{id}");
    let page = Page::resolve(
        p.limit,
        p.cursor.as_ref(),
        PLAN_DEFAULT_LIMIT,
        PLAN_MAX_LIMIT,
        &scope_key,
    )?;
    let scope = scope_of(f, c).await?;
    let judged = if c.class == Class::Agent {
        let deny = f
            .tools()
            .graph()
            .map(|g| g.deny.clone())
            .ok_or_else(|| invalid("the graph store is not open".to_owned()))?;
        let number = deny.number();
        let kept = norn::kept::kept_out(&f.writer().db, &deny)
            .await
            .map_err(fail)?;
        kept.judge(vec![id.clone()]).await.map_err(fail)?;
        if kept.keeps(&id) {
            return Err(invalid(kept.note().unwrap_or_default()));
        }
        Some((kept, deny, number))
    } else {
        None
    };
    let mut view = f
        .writer()
        .db
        .read(move |c| {
            let view = load(c, &id)?.view;
            if let Some(plan) = entity::by_id(c, &id)? {
                scope.allows_ent(c, &plan)?;
            }
            Ok(view)
        })
        .await
        .map_err(fail)?;
    if let Some((kept, deny, number)) = &judged {
        kept.judge(view.tasks.iter().map(|t| t.id.clone()).collect())
            .await
            .map_err(fail)?;
        view.tasks.retain(|t| !kept.keeps(&t.id));
        if deny.moved_since(*number).await {
            return Err(invalid(norn::deny::LIST_MOVED.to_owned()));
        }
    }
    // a task is named by its number in the plan, which is unique
    let (tasks, info) = page_vec(
        std::mem::take(&mut view.tasks),
        &page,
        &scope_key,
        |t: &runstav::methods::plans::PlanTask| t.number.clone(),
    )?;
    view.tasks = tasks;
    view.next = info.next;
    view.remaining = info.remaining;
    Ok(view)
}

/// The plan entity ID as a job's plan (`job/propose` with a plan in the graph): its text stands in for the file, so
/// the job keeps the title, the tasks with their roles and dependencies, and the repository.  The file path of the
/// pair is the entity id.
pub async fn plan_for_job(front: &dyn Host, id: &str) -> Result<(PathBuf, Plan), Error> {
    let key = id.to_owned();
    let loaded = front
        .writer()
        .db
        .read(move |c| load(c, &key))
        .await
        .map_err(fail)?;
    let num = |s: &str| -> Result<i64, Error> {
        let digits: String = s.chars().take_while(char::is_ascii_digit).collect();
        digits
            .parse()
            .map_err(|_| invalid(format!("task {s:?} has no number a job can run")))
    };
    let mut tasks = Vec::new();
    for t in &loaded.view.tasks {
        // the task's own prose first, then its steps and interfaces
        let mut body = loaded
            .bodies
            .get(&t.number)
            .map(|b| format!("{}\n\n", b.trim()))
            .unwrap_or_default();
        for s in &t.steps {
            body.push_str(&format!(
                "- [{}] {}\n",
                if s.done { "x" } else { " " },
                s.text
            ));
        }
        if let Some(i) = &t.interfaces {
            body.push_str(&format!("\nInterfaces: {i}\n"));
        }
        tasks.push(plan::PlanTask {
            n: num(&t.number)?,
            title: t.title.clone(),
            role: loaded
                .roles
                .get(&t.number)
                .cloned()
                .unwrap_or_else(|| "implement".into()),
            deps: t.deps.iter().map(|d| num(d)).collect::<Result<_, _>>()?,
            body: body.trim().to_owned(),
            profile: loaded.profiles.get(&t.number).cloned(),
            model: t.model.clone(),
        });
    }
    let hash = format!("{}:{}", loaded.view.id, loaded.view.version);
    Ok((
        PathBuf::from(id),
        Plan {
            title: loaded.view.title,
            repo: loaded
                .repo
                .map(|r| if r.ends_with('/') { r } else { format!("{r}/") }),
            tasks,
            wont_build: Vec::new(),
            pack: None,
            hash,
        },
    ))
}

// ---- writing a plan ---------------------------------------------------------------------------------------------

/// Whether the agent C may change the graph: the matrix's `graph.change` for C's session as it is (its role, agent
/// and provider; a chat's is Never), the worker column for an agent the hub does not hold.  For an outside agent
/// ([`crate::outside::who_for`]: its binding read now, no plan) OWN says whether the records changed are ones it
/// created itself; on another's its `graph.change` is Ask at most.  CHANGE is the call itself: the user's yes to its
/// card lets exactly it through once (`matrix_gate::change_grant`).
pub async fn may_change(
    f: &dyn Host,
    c: &Caller,
    plan: Option<String>,
    own: bool,
    change: norn::grants::Change,
) -> Result<(), Error> {
    use crate::matrix_gate::{ActionCtx, Gate};
    if c.class != Class::Agent {
        return Ok(());
    }
    let (who, base) = crate::outside::who_for(f, c).await?;
    let ctx = if crate::matrix_gate::is_outside(&base) {
        ActionCtx {
            own_record: own,
            change: Some(change),
            ..base
        }
    } else {
        ActionCtx {
            plan: plan.or(base.plan.clone()),
            ..base
        }
    };
    match f
        .matrix()
        .decide(
            f.settings(),
            f.writer(),
            who,
            norn::matrix::Action::GraphChange,
            ctx,
        )
        .await
    {
        Gate::Allow => Ok(()),
        Gate::Ask(card) => Err(refuse(format!(
            "the matrix asks the user first (card {card}); write the plan again once it is settled"
        ))),
        Gate::Never(why) => Err(refuse(why)),
    }
}

/// The task of PLAN with NUMBER; refused when two have it, so none is picked for the caller.
fn task_by_number(conn: &Tx, plan: i64, number: &str) -> Result<Option<Ent>, CoordError> {
    let mut found: Vec<Ent> = Vec::new();
    for n in dsts(conn, plan, "parent_of")? {
        if let Some(e) = live(conn, n)?.filter(|e| e.kind == "task")
            && number_of(&e.data, e.body.as_deref()) == Some(number)
        {
            found.push(e);
        }
    }
    if found.len() > 1 {
        let ids: Vec<&str> = found.iter().map(|e| e.id.as_str()).collect();
        return Err(CoordError::Refused(format!(
            "{number} is the number of more than one task of this plan: {}; give one of their headings another number",
            ids.join(" and ")
        )));
    }
    Ok(found.pop())
}

/// The task ID, which exists, is the step NUMBER of PLAN from now: its id, text, notes and links stay, and it gets the
/// number and the plan as a parent.
fn take_step(
    tx: &mut WTx<'_>,
    plan: &Ent,
    id: &str,
    number: &str,
    scope: &Scope,
) -> Result<(), CoordError> {
    let no = |why: String| Err(CoordError::Refused(why));
    let Some(e) =
        entity::by_id(tx.sql(), id)?.filter(|e| e.kind == "task" && e.retired_tx.is_none())
    else {
        return no(format!("no task {id}"));
    };
    scope.allows_ent(tx.sql(), &e)?;
    norn::tracker::ops::piece_writable(&e)?;
    if e.project != plan.project {
        return no(format!("{id} is a task of another project"));
    }
    let status = e.status.clone().unwrap_or_default();
    if matches!(
        status.as_str(),
        "done" | "accepted" | "dropped" | "superseded"
    ) {
        return no(format!("{id} is closed ({status}): a step is open work"));
    }
    if task_by_number(tx.sql(), plan.n, number)?.is_some_and(|other| other.n != e.n) {
        return no(format!("step {number} of this plan is another task"));
    }
    let plans: Vec<i64> = {
        let mut st = tx.sql().prepare(
            "select p.n from link l join entity p on p.n = l.src \
             where l.dst = ?1 and l.kind = 'parent_of' and l.tx_to = ?2 and p.kind = 'plan' and p.retired_tx is null",
        )?;
        st.query_map((e.n, SENTINEL), |r| r.get(0))?
            .collect::<Result<_, _>>()?
    };
    if plans.iter().any(|p| *p != plan.n) {
        return no(format!("{id} is a step of another plan"));
    }
    norn::write::process::number_step(tx, &e, number)
        .map_err(|r| CoordError::from(urdr::graph::WriteError::from(r)))?;
    if plans.is_empty() {
        recorded::link(tx, plan.n, "parent_of", e.n, Origin::Recorded, None)?;
        norn::lifecycle::stage::forget_approval(tx, &e)
            .map_err(|r| CoordError::from(urdr::graph::WriteError::from(r)))?;
    }
    Ok(())
}

pub fn write_plan(
    tx: &mut WTx<'_>,
    p: &WriteParams,
    scope: &Scope,
) -> Result<PlanWritten, CoordError> {
    // a task's model tier is one of the process's three, checked before anything is written
    for w in &p.tasks.0 {
        if let Some(t) = &w.model_tier
            && saga::record::Tier::parse(t.as_str()).is_none()
        {
            return Err(CoordError::Refused(format!(
                "task {}: {:?} is not a model tier (mechanical, standard or capable)",
                w.number.as_str(),
                t.as_str()
            )));
        }
    }
    let plan = match &p.plan {
        Some(id) => {
            let e = entity::by_id(tx.sql(), id.as_str())?
                .filter(|e| e.kind == "plan" && e.retired_tx.is_none())
                .ok_or_else(|| CoordError::Refused(format!("no plan {}", id.as_str())))?;
            scope.allows_ent(tx.sql(), &e)?;
            // a plan of a file only imported is its file's: adopt it first
            norn::tracker::ops::piece_writable(&e)?;
            if let Some(base) = p.base_version {
                let now = version(tx.sql(), e.n)?;
                if now > base {
                    return Err(CoordError::Refused(format!(
                        "held: the plan changed since version {base} (now {now}); read it again"
                    )));
                }
            }
            match &p.title {
                Some(t) => {
                    let caller = norn::lifecycle::caller_of(tx);
                    norn::plan::write(
                        tx,
                        norn::plan::PlanOp::Title {
                            plan: e,
                            title: t.as_str().to_owned(),
                        },
                        &caller,
                    )?
                }
                None => e,
            }
        }
        None => {
            // a new plan of an agent is in its own project (once that is in the graph); naming another is refused
            let named = p.project.as_ref().map(|i| i.as_str().to_owned());
            if named.is_some() {
                scope.allows_project(named.as_deref())?;
            }
            let own = match scope {
                Scope::Project { id, .. } => id.clone(),
                Scope::Anyone => None,
            };
            let project = match named.as_ref().or(own.as_ref()) {
                Some(id) => {
                    let found = entity::by_id(tx.sql(), id)?
                        .filter(|e| e.kind == "project" && e.retired_tx.is_none());
                    match (found, &named) {
                        (Some(e), _) => Some(e.n),
                        (None, Some(_)) => {
                            return Err(CoordError::Refused(format!("no project {id}")));
                        }
                        (None, None) => None,
                    }
                }
                None => None,
            };
            let title = p.title.as_ref().map(|t| t.as_str().to_owned());
            let caller = norn::lifecycle::caller_of(tx);
            norn::plan::write(
                tx,
                norn::plan::PlanOp::Create(norn::plan::PlanNew {
                    id: None,
                    home: project.map_or_else(|| norn::project::home_of_writer(tx), Home::project),
                    title,
                    body: None,
                    status: None,
                    data: json!({}),
                    origin: Origin::Recorded,
                    source: None,
                }),
                &caller,
            )?
        }
    };
    // the mutations table through the plan's one writer: the process gates read it for each task's mutations gate
    let plan = match &p.mutations {
        Some(rows) => {
            let caller = norn::lifecycle::caller_of(tx);
            norn::plan::write(
                tx,
                norn::plan::PlanOp::Mutations {
                    plan,
                    rows: json!(rows.0),
                },
                &caller,
            )?
        }
        None => plan,
    };
    let mut written: Vec<TaskId> = Vec::new();
    for w in &p.tasks.0 {
        let number = w.number.as_str();
        if let Some(s) = w.status.as_ref().map(|s| s.as_str()) {
            if !norn::tracker::STATUSES.contains(&s) {
                return Err(CoordError::Refused(format!(
                    "{s:?} is not a task status: one of {}",
                    norn::tracker::STATUSES.join(", ")
                )));
            }
            // superseded needs the task that replaced it: a `supersedes` link ending at this one
            if s == "superseded" {
                let old = task_by_number(tx.sql(), plan.n, number)?;
                if !old.as_ref().is_some_and(|e| {
                    norn::tracker::replaced_by_link(tx.sql(), e.n).unwrap_or(false)
                }) {
                    return Err(CoordError::Refused(format!(
                        "task {number} is superseded by another task: link that task first (REPLACEMENT supersedes this one)"
                    )));
                }
            }
        }
        let mut data = serde_json::Map::new();
        data.insert("number".into(), json!(number));
        for (key, v) in [
            ("model", w.model.as_ref().map(|m| m.as_str())),
            ("model_tier", w.model_tier.as_ref().map(|t| t.as_str())),
            ("role", w.role.as_ref().map(|r| r.as_str())),
            ("profile", w.profile.as_ref().map(|p| p.as_str())),
            ("body", w.body.as_ref().map(|b| b.as_str())),
            ("status_reason", w.reason.as_ref().map(|r| r.as_str())),
        ] {
            if let Some(v) = v {
                data.insert(key.into(), json!(v));
            }
        }
        if let Some(i) = &w.interfaces {
            data.insert("interfaces".into(), json!(i.as_str()));
        }
        if let Some(s) = &w.steps {
            let steps: Vec<Value> =
                s.0.iter()
                    .map(|s| json!({"done": s.done, "text": s.text.as_str()}))
                    .collect();
            data.insert("steps".into(), json!(steps));
        }
        if let Some(id) = &w.id {
            take_step(tx, &plan, id.as_str(), number, scope)?;
        }
        let task = match task_by_number(tx.sql(), plan.n, number)? {
            Some(e) => {
                scope.allows_ent(tx.sql(), &e)?;
                // a task of a plan with a view file: its text in the file changes too, at the next sync
                let (mut title, mut body) =
                    (w.title.as_ref().map(|t| Some(t.as_str().to_owned())), None);
                if e.data.get("records").is_some() {
                    let steps: Option<Vec<(bool, String)>> = w.steps.as_ref().map(|s| {
                        s.0.iter()
                            .map(|s| (s.done, s.text.as_str().to_owned()))
                            .collect()
                    });
                    let old = e.body.clone().unwrap_or_default();
                    // a reason that this one replaces is kept as a note of the task
                    if let (Some(_), Some(reason)) = (&w.status, &w.reason)
                        && saga::status::status_reason(&old).as_deref() != Some(reason.as_str())
                        && let Some(was) = saga::status::full_reason(&old)
                    {
                        norn::tracker::ops::add_note(
                            tx,
                            &e,
                            "progress",
                            &format!("The reason on the status line before this one: {was}"),
                        )?;
                    }
                    let new = saga::plan::rewrite_task(
                        &old,
                        &saga::plan::TaskRewrite {
                            title: w.title.as_ref().map(|t| t.as_str()),
                            body: w.body.as_ref().map(|b| b.as_str()),
                            steps: steps.as_deref(),
                        },
                    );
                    // the status (and its reason) go into the task's status line now, as the next sync would
                    let new = match w.status.as_ref().map(|s| s.as_str()) {
                        Some(s) => saga::status::task_with_status(
                            &new,
                            s,
                            w.reason.as_ref().map(|r| r.as_str()),
                        )
                        .unwrap_or(new),
                        None => new,
                    };
                    if new != old {
                        body = Some(Some(new));
                    }
                    // a record's task title is its number and its heading text
                    title = w
                        .title
                        .as_ref()
                        .map(|t| Some(format!("{number} {}", t.as_str())));
                }
                // the status through the task's lifecycle (refused for a task of a file only imported)
                norn::tracker::ops::write_plan_task(
                    tx,
                    &e,
                    w.status.as_ref().map(|s| s.as_str()),
                    w.reason.as_ref().map(|r| r.as_str()),
                    Changes {
                        title,
                        body,
                        data_patch: Some(Value::Object(data)),
                        ..Changes::default()
                    },
                )?;
                e
            }
            None => {
                // born open under the plan (its writer: the event row, the `parent_of` link), then the status asked
                // for through its lifecycle, as for a task the plan had
                let id = norn::tracker::new_id(tx, "task", plan.project)?;
                let caller = norn::lifecycle::caller_of(tx);
                let (e, _) = norn::lifecycle::task::create(
                    tx,
                    norn::lifecycle::task::Birth {
                        id,
                        home: Home::like(&plan),
                        title: Some(
                            w.title
                                .as_ref()
                                .map_or_else(|| number.to_owned(), |t| t.as_str().to_owned()),
                        ),
                        body: None,
                        priority: None,
                        data: Value::Object(data),
                        parent: Some(plan.clone()),
                        source: None,
                        from: norn::lifecycle::task::BirthFrom::Tracker,
                    },
                    &caller,
                )
                .map_err(|r| CoordError::from(urdr::graph::WriteError::from(r)))?;
                if let Some(s) = w.status.as_ref().map(|s| s.as_str()) {
                    norn::tracker::ops::write_plan_task(
                        tx,
                        &e,
                        Some(s),
                        w.reason.as_ref().map(|r| r.as_str()),
                        Changes::default(),
                    )?;
                }
                e
            }
        };
        written.push(TaskId {
            number: number.to_owned(),
            id: task.id,
        });
    }
    // `blocks` after every task exists, so a task may wait on one written in the same call
    for w in &p.tasks.0 {
        let Some(deps) = &w.blocks else { continue };
        let task = task_by_number(tx.sql(), plan.n, w.number.as_str())?
            .ok_or_else(|| CoordError::Refused(format!("no task {}", w.number.as_str())))?;
        let mut wanted = Vec::new();
        for d in &deps.0 {
            let dep = task_by_number(tx.sql(), plan.n, d.as_str())?.ok_or_else(|| {
                CoordError::Refused(format!(
                    "task {} waits on {}, which the plan does not have",
                    w.number.as_str(),
                    d.as_str()
                ))
            })?;
            if dep.n == task.n {
                return Err(CoordError::Refused(format!(
                    "task {} cannot wait on itself",
                    w.number.as_str()
                )));
            }
            wanted.push(dep);
        }
        // through the tracker's link writer: the links kept stay, a cycle is refused, the notices go out
        norn::tracker::ops::write_plan_blocks(tx, &task, &wanted)?;
    }
    Ok(PlanWritten {
        plan: plan.id,
        tx: tx.id() as u64,
        tasks: written,
    })
}

/// The view `plans/get` gives of PLAN (tests).
#[cfg(any(test, feature = "test-support"))]
pub fn load_view(conn: &Tx, plan: &str) -> Result<PlanView, CoordError> {
    Ok(load(conn, plan)?.view)
}

/// `plans/write` as META, with no matrix checks (tests).
#[cfg(any(test, feature = "test-support"))]
pub async fn write_plan_as(
    db: &norn::store::CoordDb,
    meta: &urdr::graph::TxMeta,
    p: &WriteParams,
    scope: &Scope,
) -> Result<PlanWritten, Error> {
    let (p, scope) = (p.clone(), scope.clone());
    db.write(meta.clone(), move |tx| write_plan(tx, &p, &scope))
        .await
        .map_err(fail)
}

pub async fn plans_write(f: &dyn Host, c: &Caller, p: WriteParams) -> Result<PlanWritten, Error> {
    if p.plan.is_none() && p.path.is_none() && c.class == Class::Agent {
        return Err(refuse(
            "an agent's new plan names its view file: path docs/plans/<repo>/<name>.md",
        ));
    }
    // the scope first: a plan outside the caller's project is refused before the matrix is asked (no card)
    let scope = scope_of(f, c).await?;
    let own = own_of_plan(f, c, &p, &scope).await?;
    let record = p
        .plan
        .as_ref()
        .map(|i| i.as_str())
        .or(p.path.as_ref().map(|r| r.as_str()))
        .unwrap_or_default();
    let change = norn::grants::Change::of("plans/write", record, &p);
    may_change(
        f,
        c,
        p.plan.as_ref().map(|i| i.as_str().to_owned()),
        own,
        change,
    )
    .await?;
    may_finish(f, c, &p, &scope).await?;
    if c.class == Class::Agent
        && p.tasks
            .0
            .iter()
            .any(|t| t.status.as_ref().is_some_and(|s| s.as_str() == "parked"))
    {
        return Err(refuse(
            "parked is the user's own choice: agents never defer (set blocked, or add a note)",
        ));
    }
    if let (None, Some(rel)) = (&p.plan, &p.path) {
        let rel = rel.as_str().to_owned();
        let actor = crate::records::write::actor_for(
            f,
            c,
            scope,
            p.project.as_ref().map(|i| i.as_str()),
            "plans/write",
        )
        .await?;
        return crate::records::write::create_plan_core(
            &f.writer().db,
            f.records(),
            &actor,
            &p,
            &rel,
        )
        .await;
    }
    f.writer()
        .write(c, "plans/write", move |tx| write_plan(tx, &p, &scope))
        .await
        .map_err(fail)
}

/// Whether the plan write P is in SCOPE (refused when not), and whether it changes only records C created itself:
/// the plan and the tasks it names, by their `created_tx`'s actor.  A new plan is the caller's own; only an outside
/// agent's answer is read ([`may_change`]).
async fn own_of_plan(
    f: &dyn Host,
    c: &Caller,
    p: &WriteParams,
    scope: &Scope,
) -> Result<bool, Error> {
    let Some(plan) = &p.plan else {
        scope
            .allows_project(p.project.as_ref().map(|i| i.as_str()))
            .map_err(fail)?;
        return Ok(true);
    };
    let ext = match c.sid.as_deref().filter(|s| crate::outside::is_ext(s)) {
        Some(sid) => Some(crate::outside::ownership_of(f, sid).await?),
        None => None,
    };
    let (plan, scope) = (plan.as_str().to_owned(), scope.clone());
    let numbers: Vec<String> = p
        .tasks
        .0
        .iter()
        .map(|t| t.number.as_str().to_owned())
        .collect();
    f.writer()
        .db
        .read(move |conn| {
            let Some(e) = live_by_id(conn, &plan)? else {
                // refused before the matrix is asked: a plan that is not there makes no card
                return Err(CoordError::Refused(format!("no plan {plan}")));
            };
            scope.allows_ent(conn, &e)?;
            let Some(me) = ext else { return Ok(true) };
            let mut ns = vec![e.n];
            for n in &numbers {
                if let Some(t) = task_by_number(conn, e.n, n)? {
                    ns.push(t.n);
                }
            }
            crate::outside::own_record(conn, &ns, &me)
        })
        .await
        .map_err(fail)
}

fn live_by_id(conn: &Tx, id: &str) -> Result<Option<Ent>, CoordError> {
    Ok(entity::by_id(conn, id)?.filter(|e| e.retired_tx.is_none()))
}

/// A task an agent marks `done` is the matrix's `task.done` (never for a worker), not just `graph.change`: the
/// status is the same fact the review and the user's own close write.
async fn may_finish(f: &dyn Host, c: &Caller, p: &WriteParams, scope: &Scope) -> Result<(), Error> {
    let done: Vec<String> = p
        .tasks
        .0
        .iter()
        .filter(|t| t.status.as_ref().is_some_and(|s| s.as_str() == "done"))
        .map(|t| t.number.as_str().to_owned())
        .collect();
    if c.class != Class::Agent || done.is_empty() {
        return Ok(());
    }
    // the user's `task-write` grant with `status.done` for every one of them stands in for the matrix's `task.done`
    // (inert while "only I close my tasks" is on); with none, the matrix decides as before
    if granted_done(f, c, p, scope, done).await? {
        return Ok(());
    }
    matrix_allows_done(
        f,
        c,
        p.plan.as_ref().map(|i| i.as_str().to_owned()),
        "marking a task done asks the user first",
        "write the plan again once it is settled",
    )
    .await
}

/// Whether C holds a `status.done` grant ([`norn::grants::may_write_task`]) for every task of plan P numbered in
/// NUMBERS.
async fn granted_done(
    f: &dyn Host,
    c: &Caller,
    p: &WriteParams,
    scope: &Scope,
    numbers: Vec<String>,
) -> Result<bool, Error> {
    let (Some(plan), Some(sid)) = (
        p.plan.as_ref().map(|i| i.as_str().to_owned()),
        c.sid.clone(),
    ) else {
        return Ok(false);
    };
    let project = match scope {
        Scope::Project { id, .. } => id.clone(),
        Scope::Anyone => None,
    };
    let at = now();
    // the tasks and their projects' folders first: the close setting reads files and the project table, which the one
    // read thread of the store never does
    let found = f
        .writer()
        .db
        .read(move |conn| {
            let Some(plan) = live_by_id(conn, &plan)? else {
                return Ok(None);
            };
            let mut tasks = Vec::new();
            for number in &numbers {
                let Some(t) = task_by_number(conn, plan.n, number)? else {
                    return Ok(None);
                };
                tasks.push((t.n, norn::tracker::project_folder(conn, t.project)?));
            }
            Ok(Some(tasks))
        })
        .await
        .map_err(fail)?;
    let Some(tasks) = found else {
        return Ok(false);
    };
    let mut rules: Vec<(i64, norn::tracker::CloseRule)> = Vec::new();
    let mut asked: Vec<(Option<PathBuf>, norn::tracker::CloseRule)> = Vec::new();
    for (n, folder) in tasks {
        let rule = match asked.iter().find(|(known, _)| *known == folder) {
            Some((_, rule)) => *rule,
            None => {
                let rule = f.tools().closes_in(folder.clone()).await;
                asked.push((folder, rule));
                rule
            }
        };
        rules.push((n, rule));
    }
    f.writer()
        .db
        .read(move |conn| {
            let project = match project {
                Some(id) => live_by_id(conn, &id)?.map(|e| e.n),
                None => None,
            };
            let outside = crate::outside::is_ext(&sid);
            let caller = norn::scope::Caller {
                class: if outside {
                    urdr::graph::Class::Ext
                } else {
                    urdr::graph::Class::Agent
                },
                actor: if outside {
                    sid.clone()
                } else {
                    format!("agent:{sid}")
                },
                session: Some(sid),
                profile: None,
                job: None,
                project,
            };
            for (n, closes) in &rules {
                if !norn::grants::may_write_task(conn, &caller, closes, *n, &["status.done"], at)? {
                    return Ok(false);
                }
            }
            Ok(true)
        })
        .await
        .map_err(fail)
}

/// Whether the matrix lets the agent C approve a record (`task.done`, the same fact as closing a task): `Ok`, or why
/// not.  Never asked of the user or the hub.
pub async fn may_approve(f: &dyn Host, c: &Caller) -> Result<(), Error> {
    if c.class != Class::Agent {
        return Ok(());
    }
    matrix_allows_done(
        f,
        c,
        None,
        "approving a record asks the user first",
        "write the record again once it is settled",
    )
    .await
}

async fn matrix_allows_done(
    f: &dyn Host,
    c: &Caller,
    plan: Option<String>,
    asks: &str,
    again: &str,
) -> Result<(), Error> {
    use crate::matrix_gate::{ActionCtx, Gate};
    let (who, base) = crate::outside::who_for(f, c).await?;
    let ctx = if crate::matrix_gate::is_outside(&base) {
        base
    } else {
        ActionCtx {
            plan: plan.or(base.plan.clone()),
            ..base
        }
    };
    match f
        .matrix()
        .decide(
            f.settings(),
            f.writer(),
            who,
            norn::matrix::Action::TaskDone,
            ctx,
        )
        .await
    {
        Gate::Allow => Ok(()),
        Gate::Ask(card) => Err(refuse(format!("{asks} (card {card}); {again}"))),
        Gate::Never(why) => Err(refuse(why)),
    }
}

// ---- reports ----------------------------------------------------------------------------------------------------

pub fn report_of(conn: &Tx, e: &Ent) -> Result<Report, CoordError> {
    let task = dsts(conn, e.n, "report_of")?
        .into_iter()
        .find_map(|n| live(conn, n).ok().flatten())
        .map(|t| t.id)
        .or_else(|| str_of(e, "task"))
        .unwrap_or_default();
    let list = |k: &str| -> Vec<String> {
        e.data
            .get(k)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    let typed = |k: &str| e.data.get(k).cloned().unwrap_or(Value::Null);
    Ok(Report {
        id: e.id.clone(),
        task,
        session: str_of(e, "session"),
        agent: str_of(e, "agent"),
        at: e.data.get("at").and_then(Value::as_f64).unwrap_or(0.0),
        tip: str_of(e, "tip").unwrap_or_default(),
        commits: list("commits"),
        checks: serde_json::from_value::<Vec<CheckRun>>(typed("checks")).unwrap_or_default(),
        decisions: serde_json::from_value::<Vec<DecisionRef>>(typed("decisions"))
            .unwrap_or_default(),
        differences: str_of(e, "differences"),
        interfaces: str_of(e, "interfaces"),
        followups: list("followups"),
        unrecorded: list("unrecorded"),
    })
}

pub async fn reports_get(f: &dyn Host, c: &Caller, p: ReportsParams) -> Result<Reports, Error> {
    let scope = scope_of(f, c).await?;
    Ok(reports_get_in(f, scope, p).await?.0)
}

/// `reports/get` for a caller whose reach is SCOPE: a report or task of another project is refused. With the answer,
/// the line that says how many reports the deny list left out of it.
pub async fn reports_get_in(
    f: &dyn Host,
    scope: Scope,
    p: ReportsParams,
) -> Result<(Reports, Option<String>), Error> {
    // the cursor is read before the task: a cursor of another task is refused first
    let scope_key = format!(
        "reports/get|{}|{}",
        p.task.as_ref().map_or("", |t| t.as_str()),
        p.id.as_ref().map_or("", |t| t.as_str())
    );
    let page = Page::resolve(
        p.limit,
        p.cursor.as_ref(),
        REPORTS_DEFAULT_LIMIT,
        REPORTS_MAX_LIMIT,
        &scope_key,
    )?;
    // an agent's answer is judged; the user's own lacks nothing
    let judged = !matches!(scope, Scope::Anyone);
    let mut all = f
        .writer()
        .db
        .read(move |c| {
            let ents = match (&p.task, &p.id) {
                (Some(t), _) => {
                    let t = entity::by_id(c, t.as_str())?
                        .ok_or_else(|| CoordError::Refused(format!("no task {}", t.as_str())))?;
                    scope.allows_ent(c, &t)?;
                    reports_of(c, t.n)?
                }
                (_, Some(id)) => vec![
                    entity::by_id(c, id.as_str())?
                        .filter(|e| e.kind == "report" && e.retired_tx.is_none())
                        .ok_or_else(|| CoordError::Refused(format!("no report {}", id.as_str())))?,
                ],
                _ => Vec::new(),
            };
            for e in &ents {
                scope.allows_ent(c, e)?;
            }
            let reports: Vec<Report> = ents
                .iter()
                .map(|e| report_of(c, e))
                .collect::<Result<_, _>>()?;
            Ok(reports)
        })
        .await
        .map_err(fail)?;
    let mut note = None;
    if judged {
        // a report goes with its task: the deny list judges each before the page is cut, and is asked again before
        // the answer leaves
        let number = f.tools().graph().map(|g| (g.deny.clone(), g.deny.number()));
        let held = crate::brief::held(f, all.iter().map(|r| r.id.clone()).collect()).await;
        all.retain(|r| !held.contains(&r.id));
        if let Some((deny, number)) = number
            && deny.moved_since(number).await
        {
            return Err(refuse(norn::deny::LIST_MOVED));
        }
        note = (!held.is_empty())
            .then(|| format!("{} report(s) are kept out by your deny list", held.len()));
    }
    // a report is named by its id, which is unique
    let (reports, info) = page_vec(all, &page, &scope_key, |r: &Report| r.id.clone())?;
    let reports = Reports {
        reports,
        next: info.next,
        remaining: info.remaining,
    };
    Ok((reports, note))
}

/// The task entity of a session's `task` and `job` (a `task:` id, `JOB#N`, or `N` with the job).
fn task_entity(task: &str, job: Option<&str>) -> Option<String> {
    if task.starts_with("task:") {
        Some(task.to_owned())
    } else if task.contains('#') {
        Some(norn::write::tasks::entity_id(task))
    } else {
        Some(norn::write::tasks::entity_id(&format!("{}#{task}", job?)))
    }
}

/// The last fenced `drgnx-report` block of TEXT as a report; `None` when there is no block.  A block that is not a
/// valid report is an error (the schema is the tool's).
pub fn fallback_block(text: &str) -> Option<Result<ReportSubmit, String>> {
    let start = text.rfind("```drgnx-report")?;
    let rest = &text[start + "```drgnx-report".len()..];
    let body = rest.split("```").next().unwrap_or(rest);
    Some(serde_json::from_str::<ReportSubmit>(body.trim()).map_err(|e| e.to_string()))
}

/// A session that has no drgnx tools ended its turn with a `drgnx-report` block in MESSAGE: validate it and submit it
/// as that session's agent (the same filing as `report_submit`).  Nothing happens without a block, without a task, or
/// when the task is already in review or done.  Answers the report's id.
pub async fn submit_fallback(
    writer: &Writer,
    session: &str,
    task: Option<&str>,
    job: Option<&str>,
    message: &str,
) -> Option<Result<String, String>> {
    let report = fallback_block(message)?;
    let task = task_entity(task?, job)?;
    let report = match report {
        Ok(r) => r,
        Err(e) => {
            return Some(Err(format!(
                "the drgnx-report block is not a valid report: {e}"
            )));
        }
    };
    let caller = crate::runner::service();
    let sid = session.to_owned();
    let out = writer
        .write(&caller, "reports/fallback", move |tx| {
            let status = entity::by_id(tx.sql(), &task)?.and_then(|e| e.status);
            if matches!(status.as_deref(), Some("in-review" | "done")) {
                return Ok(None);
            }
            norn::write::reports::file(tx, &task, &sid, Some(&sid), &report, now()).map(Some)
        })
        .await;
    match out {
        Ok(Some(filed)) => {
            writer.signals.events_soon();
            Some(Ok(filed.report))
        }
        Ok(None) => None,
        Err(e) => Some(Err(e.to_string())),
    }
}

/// A conclusion an agent without drgnx's tools put in a fenced `drgnx-conclusion` block: `{kind, text, sources}`.
#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
pub struct ConclusionBlock {
    /// `finding` or `decision`.
    pub kind: String,
    pub text: String,
    #[serde(default)]
    pub sources: Vec<norn::write::work::Source>,
}

/// The last fenced `drgnx-conclusion` block of TEXT; `None` when there is none, or it is not a valid conclusion
/// (unknown kind, no text, a bad or too long source list): a malformed block is ignored, never half-recorded.
pub fn conclusion_block(text: &str) -> Option<ConclusionBlock> {
    let start = text.rfind("```drgnx-conclusion")?;
    let rest = &text[start + "```drgnx-conclusion".len()..];
    let body = rest.split("```").next().unwrap_or(rest);
    let block: ConclusionBlock = serde_json::from_str(body.trim()).ok()?;
    let ok = matches!(block.kind.as_str(), "finding" | "decision")
        && !block.text.trim().is_empty()
        && norn::write::work::check_sources(&block.sources).is_ok();
    ok.then_some(block)
}

/// A session without drgnx's tools ended its turn with a `drgnx-conclusion` block in MESSAGE: record it as that
/// session's finding (a note about its task) or decision, labelled `from-text`.  Nothing happens without a valid block
/// or a task.  Answers the new entity's id.
pub async fn record_conclusion_fallback(
    writer: &Writer,
    session: &str,
    task: Option<&str>,
    job: Option<&str>,
    message: &str,
) -> Option<Result<String, String>> {
    let block = conclusion_block(message)?;
    let task = task_entity(task?, job)?;
    let caller = crate::runner::service();
    let sid = session.to_owned();
    let out = writer
        .write(&caller, "conclusions/fallback", move |tx| {
            let Some(task_ent) = entity::by_id(tx.sql(), &task)? else {
                return Ok(None);
            };
            let sources = (!block.sources.is_empty()).then(|| json!(block.sources));
            if block.kind == "decision" {
                let d = norn::write::decisions::Decide {
                    kind: "build".into(),
                    subject: runstav::text::one_line(&block.text, 80, false),
                    task: Some(task.clone()),
                    reason: Some(block.text.clone()),
                    author: format!("agent:{sid}"),
                    ..Default::default()
                };
                let norn::write::decisions::DecideResult::Ok { n, .. } =
                    norn::write::decisions::decide(tx, d, now())?
                else {
                    return Ok(None);
                };
                let id = format!("decision:{n}");
                if let Some(e) = entity::by_id(tx.sql(), &id)? {
                    let patch = json!({"origin": "from-text", "session": sid, "sources": sources});
                    recorded::mark(tx, e.n, patch)?;
                }
                return Ok(Some(id));
            }
            let id = norn::tracker::new_id(tx, "note", task_ent.project)?;
            let mut data = json!({"kind": "finding", "origin": "from-text", "session": sid});
            if let Some(s) = sources {
                data["sources"] = s;
            }
            let note = recorded::create(
                tx,
                Record {
                    id: id.clone(),
                    kind: "note".into(),
                    home: Home::like(&task_ent),
                    title: Some(runstav::text::one_line(&block.text, 80, false)),
                    status: None,
                    body: Some(block.text.clone()),
                    data,
                    origin: Origin::Recorded,
                    source: None,
                },
            )?;
            recorded::link(tx, note.n, "about", task_ent.n, Origin::Recorded, None)?;
            Ok(Some(id))
        })
        .await;
    match out {
        Ok(Some(id)) => {
            writer.signals.events_soon();
            Some(Ok(id))
        }
        Ok(None) => None,
        Err(e) => Some(Err(e.to_string())),
    }
}

// ---- commits and decisions --------------------------------------------------------------------------------------

pub fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) -> villa::Result<String> {
    let out = crate::proc::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .output(b)?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(villa::Error::unavailable(
            String::from_utf8_lossy(&out.stderr).trim(),
        ))
    }
}

/// The commits of REPO's HEAD that BASE does not have, oldest first, merge commits left out (the hub's own are never
/// linked), each with its subject.
pub fn commits_since(b: &saman::Blocking, repo: &Path, base: &str) -> Vec<(String, String)> {
    let range = format!("{base}..HEAD");
    git(
        b,
        repo,
        &[
            "log",
            "--reverse",
            "--no-merges",
            "--format=%H%x09%s",
            &range,
        ],
    )
    .map(|o| {
        o.lines()
            .filter_map(|l| {
                let (sha, subject) = l.split_once('\t')?;
                Some((sha.to_owned(), subject.to_owned()))
            })
            .collect()
    })
    .unwrap_or_default()
}

/// Make each of COMMITS (sha, subject; oldest first) an entity and link it (`implements`) to every decision SESSION
/// recorded that no commit implements yet; a commit already known is left as it is.  Decisions recorded before the
/// session's next commit belong to that commit (the brief asks for one commit per decision); none: unlinked.
pub fn link_commits_in(
    b: &saman::Blocking,
    tx: &mut WTx<'_>,
    session: &str,
    repo: &Path,
    commits: &[(String, String)],
) -> Result<Vec<String>, CoordError> {
    let mut made = Vec::new();
    for (sha, subject) in commits {
        let id = format!("commit:{sha}");
        if entity::by_id(tx.sql(), &id)?.is_some() {
            continue;
        }
        // the commit is its session's work; a session with no record: the repository's
        let home = match entity::by_id(tx.sql(), &format!("session:{session}"))? {
            Some(s) => Home::like(&s),
            None => norn::project::home_at(tx.sql(), repo)?,
        };
        let c = recorded::create(
            tx,
            Record {
                id: id.clone(),
                kind: "commit".into(),
                home,
                title: Some(subject.clone()),
                status: None,
                body: None,
                data: {
                    let mut d =
                        json!({"sha": sha, "repo": repo.to_string_lossy(), "session": session});
                    // the run's store keeps the commit once the task's tree is removed
                    if let Some(store) = store_beside(b, repo) {
                        d["store"] = json!(store.to_string_lossy());
                    }
                    d
                },
                origin: Origin::Recorded,
                source: None,
            },
        )?;
        let open: Vec<i64> = {
            let mut st = tx.sql().prepare(
                "select n from entity where kind = 'decision' and retired_tx is null \
                 and json_extract(data, '$.session') = ?1 \
                 and n not in (select dst from link where kind = 'implements' and tx_to = ?2) order by n",
            )?;
            let rows = st.query_map((session, SENTINEL), |r| r.get(0))?;
            rows.collect::<Result<_, _>>()?
        };
        for d in open {
            recorded::link(tx, c.n, "implements", d, Origin::Recorded, None)?;
        }
        made.push(id);
    }
    Ok(made)
}

/// The run store beside a task's tree (`<root>/<run>/<task>` has `<root>/<run>.git`), when there is one.
fn store_beside(b: &saman::Blocking, tree: &Path) -> Option<PathBuf> {
    let run = tree.parent()?;
    let name = run.file_name()?.to_string_lossy().into_owned();
    Some(run.with_file_name(format!("{name}.git"))).filter(|s| eitri::fs::is_dir(b, s))
}

/// The folder to read a commit's history in, from its entity's DATA: the run's trusted store when it has one, else
/// the recorded repository while it is there and TOUCHED does not name it (plain git never runs where a sandboxed
/// agent worked).
pub fn store_in(
    b: &saman::Blocking,
    data: &Value,
    touched: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let dir = |key: &str| {
        data.get(key)
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .filter(|p| eitri::fs::is_dir(b, p))
    };
    dir("store").or_else(|| dir("repo").filter(|r| !touched(r)))
}

/// [`store_in`] with the hub's touched-folder ledger.
pub async fn store_of(f: &dyn Host, data: &Value) -> Option<PathBuf> {
    let repo = data
        .get("repo")
        .and_then(Value::as_str)
        .map(PathBuf::from)?;
    let touched = f.runs().git().is_touched(&repo).await.unwrap_or(true);
    let data = data.clone();
    crate::clock::blocking(move |b| store_in(b, &data, &|_| touched))
        .await
        .ok()
        .flatten()
}

/// The commit SESSION's earliest step with a recorded head saw: where its own commits start (a hint; git may not know
/// it, and then nothing links).
pub fn session_base(conn: &Tx, session: &str) -> Result<Option<String>, CoordError> {
    match conn.query_row(
        "select head from step where session = ?1 and head is not null order by seq limit 1",
        [format!("session:{session}")],
        |r| r.get(0),
    ) {
        Ok(h) => Ok(Some(h)),
        Err(urdr::SqliteError::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// After a tool step of SESSION in CWD: link the commits gained since the job branch (a task's tree), or since the
/// session's first recorded head (a session with no job task: a chat).  Best effort; git runs in a blocking task.
/// PLAIN_GIT says plain git may run in CWD (no sandboxed agent worked there: [`crate::runner::RunGit::is_touched`]);
/// where it may not, nothing is linked.
pub async fn link_new_commits(
    writer: &Writer,
    session: &str,
    task: Option<&str>,
    cwd: &Path,
    plain_git: bool,
) {
    if !plain_git {
        return;
    }
    let job = task.and_then(|t| t.strip_prefix("task:").unwrap_or(t).split_once('#'));
    let base = match job {
        Some((job, _)) => format!("job/{job}"),
        None => {
            let sid = session.to_owned();
            match writer.db.read(move |c| session_base(c, &sid)).await {
                Ok(Some(b)) => b,
                _ => return,
            }
        }
    };
    let dir = cwd.to_path_buf();
    let commits = crate::clock::blocking(move |b| commits_since(b, &dir, &base))
        .await
        .unwrap_or_default();
    if commits.is_empty() {
        return;
    }
    let (sid, dir) = (session.to_owned(), cwd.to_path_buf());
    let caller = crate::runner::service();
    if let Err(e) = writer
        .write(&caller, "commits/link", move |tx| {
            // the writer's thread is no runtime's: it takes its own token
            saman::entry(|b| link_commits_in(b, tx, &sid, &dir, &commits))
                .expect("the writer's thread takes a token")
        })
        .await
    {
        tracing::warn!(session, "commits not linked: {e}");
    }
}

/// One changed range of a commit: the path, and the old and new line ranges (first, last).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Range {
    pub path: String,
    pub old: (u64, u64),
    pub new: (u64, u64),
}

fn span(start: u64, len: u64) -> (u64, u64) {
    (start, start + len.max(1) - 1)
}

/// The ranges COMMIT changed (`git diff-tree -U0`, renames off).
pub fn hunks_of(b2: &saman::Blocking, repo: &Path, commit: &str) -> Vec<Range> {
    let Ok(out) = git(
        b2,
        repo,
        &[
            "diff-tree",
            "--root",
            "-p",
            "-U0",
            "--no-color",
            "--no-renames",
            "--no-commit-id",
            "-r",
            commit,
        ],
    ) else {
        return Vec::new();
    };
    let (mut path, mut ranges) = (String::new(), Vec::new());
    for line in out.lines() {
        if let Some(p) = line.strip_prefix("+++ b/") {
            path = p.to_owned();
        } else if line.starts_with("--- /dev/null") || line.starts_with("--- a/") {
            // the old side's name; the new side names the path
        } else if let Some(h) = line.strip_prefix("@@ -") {
            let mut it = h.split(' ');
            let (Some(old), Some(new)) = (it.next(), it.next()) else {
                continue;
            };
            let pair = |s: &str| -> Option<(u64, u64)> {
                let s = s.trim_start_matches('+');
                let (a, b) = s.split_once(',').unwrap_or((s, "1"));
                Some((a.parse().ok()?, b.parse().ok()?))
            };
            if let (Some((os, ol)), Some((ns, nl))) = (pair(old), pair(new)) {
                ranges.push(Range {
                    path: path.clone(),
                    old: span(os, ol),
                    new: span(ns, nl),
                });
            }
        }
    }
    ranges
}

fn overlap(a: (u64, u64), b: (u64, u64)) -> bool {
    a.0 <= b.1 && b.0 <= a.1
}

/// The later changes that touched lines COMMITS changed: for each commit, every commit after it on HEAD whose old
/// side overlaps the commit's new side, as the lines of the commit's change that were touched again.  Computed from
/// git; line numbers are not followed through the commits between (an approximation, labelled `computed`).
pub fn later_hunks(b: &saman::Blocking, repo: &Path, commits: &[String]) -> Vec<Hunk> {
    let mut out: Vec<Hunk> = Vec::new();
    for c in commits {
        let mine = hunks_of(b, repo, c);
        if mine.is_empty() {
            continue;
        }
        let range = format!("{c}..HEAD");
        let Ok(later) = git(b, repo, &["rev-list", "--reverse", "--no-merges", &range]) else {
            continue;
        };
        for l in later.lines().filter(|l| !commits.iter().any(|x| x == l)) {
            for h in hunks_of(b, repo, l) {
                for m in mine.iter().filter(|m| m.path == h.path) {
                    if overlap(h.old, m.new) {
                        let hunk = Hunk {
                            commit: l.to_owned(),
                            path: h.path.clone(),
                            lines: (h.old.0.max(m.new.0), h.old.1.min(m.new.1)),
                        };
                        if !out.contains(&hunk) {
                            out.push(hunk);
                        }
                    }
                }
            }
        }
    }
    out
}

/// `decisions/accept`: the user accepts a proposed decision.
pub async fn decision_accept(
    f: &dyn Host,
    _c: &Caller,
    p: AcceptParams,
) -> Result<Accepted, Error> {
    let raw = p.decision.as_str().to_owned();
    let number = raw
        .strip_prefix("decision:")
        .unwrap_or(&raw)
        .trim_start_matches('#')
        .to_owned();
    let n: i64 = number.parse().map_err(|_| {
        Error::new(
            ErrorCode::InvalidParams,
            format!("{raw} is not a decision number"),
        )
    })?;
    let at = crate::clock::wall_secs();
    f.writer()
        .db
        .write(
            urdr::graph::TxMeta::new("user", urdr::graph::Class::User, "decisions/accept"),
            move |tx| {
                if norn::write::decisions::accept(tx, n, "user", at)? {
                    Ok(())
                } else {
                    Err(CoordError::Refused(format!(
                        "decision {n} is not there or is not proposed: only a proposed decision is accepted"
                    )))
                }
            },
        )
        .await
        .map_err(|e| match e {
            CoordError::Refused(m) | CoordError::Missing(m) | CoordError::Conflict(m) => Error::new(ErrorCode::InvalidParams, m),
            e => fail(e),
        })?;
    Ok(Accepted {
        decision: format!("decision:{n}"),
        status: "current".into(),
    })
}

pub async fn decision_effects(
    f: &dyn Host,
    _: &Caller,
    p: EffectsParams,
) -> Result<Effects, Error> {
    let raw = p.decision.as_str().to_owned();
    let id = if raw.starts_with("decision:") {
        raw
    } else {
        format!("decision:{}", raw.trim_start_matches('#'))
    };
    let key = id.clone();
    let commits: Vec<(String, Value)> = f
        .writer()
        .db
        .read(move |c| {
            let d = entity::by_id(c, &key)?
                .filter(|e| e.kind == "decision" && e.retired_tx.is_none())
                .ok_or_else(|| CoordError::Refused(format!("no decision {key}")))?;
            let mut out = Vec::new();
            for n in srcs(c, d.n, "implements")? {
                if let Some(e) = live(c, n)?.filter(|e| e.kind == "commit") {
                    out.push((
                        str_of(&e, "sha")
                            .unwrap_or_else(|| e.id.trim_start_matches("commit:").into()),
                        e.data.clone(),
                    ));
                }
            }
            Ok(out)
        })
        .await
        .map_err(fail)?;
    let shas: Vec<String> = commits.iter().map(|(s, _)| s.clone()).collect();
    let mut repo = None;
    for (_, data) in &commits {
        if let Some(r) = store_of(f, data).await {
            repo = Some(r);
            break;
        }
    }
    let later_hunks = match repo {
        Some(repo) => {
            let shas = shas.clone();
            crate::clock::blocking(move |b| later_hunks(b, &repo, &shas))
                .await
                .map_err(|e| internal(e.to_string()))?
        }
        None => Vec::new(),
    };
    Ok(Effects {
        decision: id,
        commits: shas,
        later_hunks,
        label: "computed".into(),
    })
}

/// What depends on a decision, computed from git: the decisions (by number) and the later commits that touched lines
/// its commits changed, again and again until nothing more does.  Labelled `computed`.
#[derive(Clone, Debug, PartialEq)]
pub struct Dependents {
    pub decisions: Vec<i64>,
    pub commits: Vec<String>,
    pub label: &'static str,
}

/// The fixed point behind [`dependents`], reading history in STORE.  Each round reads the store, then runs git for the
/// frontier in one hop on a blocking thread: never git inside a read of the store (its one read thread serves every
/// read).
pub async fn dependents_in(db: &CoordDb, store: &Path, n: i64) -> Result<Dependents, Error> {
    let mut seen: Vec<String> = db
        .read(move |conn| {
            let mut out = Vec::new();
            if let Some(d) = entity::by_id(conn, &format!("decision:{n}"))? {
                for c in srcs(conn, d.n, "implements")? {
                    if let Some(e) = live(conn, c)?.filter(|e| e.kind == "commit") {
                        out.push(
                            str_of(&e, "sha")
                                .unwrap_or_else(|| e.id.trim_start_matches("commit:").into()),
                        );
                    }
                }
            }
            Ok(out)
        })
        .await
        .map_err(fail)?;
    let mut frontier = seen.clone();
    let (mut decisions, mut commits) = (std::collections::BTreeSet::new(), Vec::new());
    while !frontier.is_empty() {
        let at = store.to_path_buf();
        let hunks = crate::clock::blocking(move |b| later_hunks(b, &at, &frontier))
            .await
            .map_err(|e| internal(e.to_string()))?;
        let mut next = Vec::new();
        for h in hunks {
            if !seen.contains(&h.commit) {
                seen.push(h.commit.clone());
                commits.push(h.commit.clone());
                next.push(h.commit);
            }
        }
        let shas = next.clone();
        let found: Vec<i64> = db
            .read(move |conn| {
                let mut out = Vec::new();
                for sha in &shas {
                    let Some(c) = entity::by_id(conn, &format!("commit:{sha}"))? else {
                        continue;
                    };
                    for d in dsts(conn, c.n, "implements")? {
                        if let Some(e) = live(conn, d)?.filter(|e| {
                            e.kind == "decision" && e.status.as_deref() != Some("withdrawn")
                        }) && let Some(m) =
                            e.id.strip_prefix("decision:").and_then(|m| m.parse().ok())
                            && m != n
                        {
                            out.push(m);
                        }
                    }
                }
                Ok(out)
            })
            .await
            .map_err(fail)?;
        decisions.extend(found);
        frontier = next;
    }
    Ok(Dependents {
        decisions: decisions.into_iter().collect(),
        commits,
        label: "computed",
    })
}

/// Decision N's dependents (see [`Dependents`]), read in the run's trusted store, else the untouched repository.  No
/// store to read: none.  Git runs on a blocking thread between the reads of the store ([`dependents_in`]), never
/// inside one and never on the tick.
pub async fn dependents(f: &dyn Host, n: i64) -> Result<Dependents, Error> {
    let key = format!("decision:{n}");
    let datas: Vec<Value> = f
        .writer()
        .db
        .read(move |c| {
            let mut out = Vec::new();
            if let Some(d) = entity::by_id(c, &key)? {
                for s in srcs(c, d.n, "implements")? {
                    if let Some(e) = live(c, s)?.filter(|e| e.kind == "commit") {
                        out.push(e.data.clone());
                    }
                }
            }
            Ok(out)
        })
        .await
        .map_err(fail)?;
    let mut store = None;
    for data in &datas {
        if let Some(s) = store_of(f, data).await {
            store = Some(s);
            break;
        }
    }
    let Some(store) = store else {
        return Ok(Dependents {
            decisions: Vec::new(),
            commits: Vec::new(),
            label: "computed",
        });
    };
    dependents_in(&f.writer().db, &store, n).await
}
