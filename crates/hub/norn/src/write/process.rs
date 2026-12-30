//! The loop's records (work tracking §5.13, "The loop as records"): a `dispatch` (a task sent to an implementer's
//! session with its model tier and fix round), an `impl_report` (that implementer's report), a review finding added
//! (which moves a review to its fix round), a review that found nothing, and a `ruling` (a decision of the controller,
//! which lets a waiting round go on). Each write moves the task's stage through [`crate::lifecycle::stage`]: nothing
//! else does.
//!
//! The writes are the hub's own records: the tool layer checks who calls, and the stage owner and the finding owner
//! see the hub as the caller, because a gate and a fix are facts only the hub records.

use serde_json::{Value, json};
use urdr::graph::Tx;
use urdr::graph::entity::{self, Changes, Ent, EntityNew, Home, Origin};

use super::package::short;
use crate::lifecycle::finding;
use crate::lifecycle::stage::{self, Event, GateName, ProcessWhy, Stage, Tier};
use crate::lifecycle::{self, Refused};
use crate::scope::Caller;

/// A dispatch: TASK goes to SESSION at TIER, for ROUND (0: the first build).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DispatchIn {
    pub task: String,
    pub session: String,
    /// None: the caller named none, which is refused.
    pub tier: Option<Tier>,
    pub round: u8,
}

/// How an implementer ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImplStatus {
    Done,
    DoneWithConcerns,
    NeedsContext,
    Blocked,
}

impl ImplStatus {
    pub fn word(self) -> &'static str {
        match self {
            ImplStatus::Done => "done",
            ImplStatus::DoneWithConcerns => "done_with_concerns",
            ImplStatus::NeedsContext => "needs_context",
            ImplStatus::Blocked => "blocked",
        }
    }

    pub fn parse(word: &str) -> Option<ImplStatus> {
        [
            ImplStatus::Done,
            ImplStatus::DoneWithConcerns,
            ImplStatus::NeedsContext,
            ImplStatus::Blocked,
        ]
        .into_iter()
        .find(|s| s.word() == word)
    }
}

/// An implementer's report of TASK.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImplReportIn {
    pub task: String,
    pub status: ImplStatus,
    pub commits: Vec<String>,
    pub concerns: Vec<String>,
    /// The ids of the run records the implementer ran.
    pub runs: Vec<String>,
}

/// A ruling of the controller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RulingIn {
    /// The plan it is listed under, at its end.
    pub plan: Option<String>,
    /// The task whose waiting round it lets go on.
    pub task: Option<String>,
    pub what: String,
    pub why: String,
    pub cost_if_wrong: String,
}

fn task_ent(conn: &urdr::Connection, id: &str) -> Result<Ent, Refused> {
    entity::by_id(conn, id)?
        .filter(|e| e.kind == "task" && e.retired_tx.is_none())
        .ok_or_else(|| Refused::Missing {
            kind: "task",
            id: id.to_owned(),
        })
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

/// Whether two owned paths are one or one holds the other.
fn clash(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim_end_matches('/'), b.trim_end_matches('/'));
    a == b || b.starts_with(&format!("{a}/")) || a.starts_with(&format!("{b}/"))
}

/// The first task of the same wave that another agent holds (a dispatch, or a claim) and that owns a path the task TASK
/// owns: its id and the path.  `claim_task` asks it before a claim, as `dispatch` does before a dispatch.
pub fn claim_overlap(
    conn: &urdr::Connection,
    task: &str,
) -> Result<Option<(String, String)>, Refused> {
    let e = task_ent(conn, task)?;
    overlap(conn, &e)
}

/// The first task of the same wave that is dispatched or claimed (has an implementer or a claim, is not finished) and
/// owns a path the task E owns: its id and the path.
fn overlap(conn: &urdr::Connection, e: &Ent) -> Result<Option<(String, String)>, Refused> {
    let Some(wave) = e.data["wave"].as_i64() else {
        return Ok(None);
    };
    let mine = strings(&e.data["owned"]);
    if mine.is_empty() {
        return Ok(None);
    }
    let mut st = conn.prepare(
        "select id from entity where kind = 'task' and retired_tx is null and id != ?1 \
         and json_extract(data, '$.wave') = ?2 \
         and (json_extract(data, '$.implementer') is not null or status = 'claimed') order by n",
    )?;
    let ids: Vec<String> = st
        .query_map((&e.id, wave), |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for id in ids {
        if stage::read(conn, &id).is_ok_and(|s| s == Stage::Finish) {
            continue;
        }
        let other = task_ent(conn, &id)?;
        for p in strings(&other.data["owned"]) {
            if let Some(m) = mine.iter().find(|m| clash(m, &p)) {
                return Ok(Some((id, m.clone())));
            }
        }
    }
    Ok(None)
}

fn patch_task(tx: &mut Tx<'_>, e: &Ent, patch: Value) -> Result<(), Refused> {
    entity::update(
        tx,
        e.n,
        None,
        Changes {
            data_patch: Some(patch),
            ..Changes::default()
        },
    )?;
    Ok(())
}

/// The task E is a plan's step with the number NUMBER from now.
pub fn number_step(tx: &mut Tx<'_>, e: &Ent, number: &str) -> Result<(), Refused> {
    patch_task(tx, e, json!({"number": number}))
}

/// A dispatch recorded; its id.
pub fn dispatch(
    tx: &mut Tx<'_>,
    d: DispatchIn,
    caller: &Caller,
    _now: f64,
) -> Result<String, Refused> {
    let Some(tier) = d.tier else {
        return Err(Refused::Process(ProcessWhy::NoTier));
    };
    let e = task_ent(tx.sql(), &d.task)?;
    let cur = stage::ensure(tx, &d.task, caller)?;
    let implementer = e.data["implementer"].as_str().map(str::to_owned);
    match &cur {
        Stage::Build if d.round == 0 => {}
        Stage::Build => {
            return Err(Refused::Process(ProcessWhy::WrongRound {
                stage: 0,
                asked: d.round,
            }));
        }
        Stage::Fix {
            round,
            tier: needs,
            fresh,
        } => {
            if *round != d.round {
                return Err(Refused::Process(ProcessWhy::WrongRound {
                    stage: *round,
                    asked: d.round,
                }));
            }
            if let Some(imp) = &implementer {
                if *fresh && *imp == d.session {
                    return Err(Refused::Process(ProcessWhy::NotFresh {
                        implementer: imp.clone(),
                    }));
                }
                if !*fresh && *imp != d.session {
                    return Err(Refused::Process(ProcessWhy::NotTheImplementer {
                        implementer: imp.clone(),
                    }));
                }
            }
            if *fresh && tier < *needs {
                return Err(Refused::Process(ProcessWhy::TierTooLow { needs: *needs }));
            }
        }
        Stage::Waiting {
            on: stage::StageWait::Ruling(n),
            ..
        } => return Err(Refused::Process(ProcessWhy::NeedsRuling { round: *n })),
        other => {
            return Err(Refused::Process(ProcessWhy::NotDispatchable {
                stage: other.word(),
            }));
        }
    }
    if let Some((with, path)) = overlap(tx.sql(), &e)? {
        return Err(Refused::Process(ProcessWhy::Overlap { with, path }));
    }
    if implementer.is_none() {
        patch_task(tx, &e, json!({"implementer": d.session}))?;
    }
    let id = format!(
        "dispatch:{}",
        short(&format!("{}\0{}\0{}", d.task, d.round, d.session))
    );
    if entity::by_id(tx.sql(), &id)?.is_some() {
        return Ok(id);
    }
    let rec = entity::create(
        tx,
        EntityNew {
            id: id.clone(),
            kind: "dispatch".into(),
            home: Home::like(&e),
            title: Some(format!("{} to {} (round {})", d.task, d.session, d.round)),
            status: Some("done".into()),
            body: None,
            priority: None,
            assignee: None,
            data: json!({
                "task": d.task, "session": d.session, "tier": tier.word(), "round": d.round,
            }),
            origin: Origin::Recorded,
            source: None,
        },
    )?;
    crate::recorded::link(tx, rec.n, "dispatch_of", e.n, Origin::Recorded, None)?;
    Ok(id)
}

/// An implementer's report recorded; its id and the stage the task is in after it (a `Done` report with the gates met
/// goes on to review).
pub fn impl_report(
    tx: &mut Tx<'_>,
    r: ImplReportIn,
    caller: &Caller,
    now: f64,
) -> Result<(String, Stage), Refused> {
    let e = task_ent(tx.sql(), &r.task)?;
    let cur = stage::ensure(tx, &r.task, caller)?;
    let hub = lifecycle::hub();
    let mut after = cur.clone();
    if r.status == ImplStatus::Done && matches!(cur, Stage::Build | Stage::Fix { .. }) {
        // the gate first: a report is a claim, the hub's runs are the evidence
        let green = stage::gates_met(tx.sql(), &r.task)?
            .into_iter()
            .find(|(g, _)| *g == GateName::Green)
            .map(|(_, ev)| ev);
        // a task that ends with its steps has no run of its own
        if green.is_none() && !(cur == Stage::Build && stage::ends_by_steps(tx.sql(), &r.task)?) {
            return Err(Refused::Gate(GateName::Green));
        }
        after = stage::transition(tx, &r.task, Event::Advance, &hub, now)?;
        if let Stage::Fix { round, .. } = cur
            && let Some(green) = &green
        {
            // the round fixed what it was for; a minor finding stays open as a note
            for f in finding::blocking_for(tx.sql(), &r.task)? {
                finding::transition(
                    tx,
                    &f,
                    finding::Event::Fix {
                        round,
                        run: green.clone(),
                    },
                    &hub,
                    now,
                )?;
            }
        }
    }
    let n = tx
        .sql()
        .query_row(
            "select count(*) from entity where kind = 'impl_report' and json_extract(data, '$.task') = ?1",
            [&r.task],
            |row| row.get::<_, i64>(0),
        )?;
    let id = format!("impl_report:{}", short(&format!("{}\0{n}", r.task)));
    let rec = entity::create(
        tx,
        EntityNew {
            id: id.clone(),
            kind: "impl_report".into(),
            home: Home::like(&e),
            title: Some(format!("{}: {}", r.task, r.status.word())),
            status: Some("done".into()),
            body: None,
            priority: None,
            assignee: None,
            data: json!({
                "task": r.task, "status": r.status.word(), "commits": r.commits,
                "concerns": r.concerns, "runs": r.runs,
            }),
            origin: Origin::Recorded,
            source: None,
        },
    )?;
    crate::recorded::link(tx, rec.n, "impl_report_of", e.n, Origin::Recorded, None)?;
    Ok((id, after))
}

/// A review finding recorded; its id and the stage after it (a review that found something goes to its fix round).
pub fn finding_added(
    tx: &mut Tx<'_>,
    new: finding::New,
    caller: &Caller,
    now: f64,
) -> Result<(String, Stage), Refused> {
    let task = new.task.clone();
    let rejected = new.verdict == finding::Verdict::Rejected;
    task_ent(tx.sql(), &task)?;
    let cur = stage::ensure(tx, &task, caller)?;
    let hub = lifecycle::hub();
    let id = finding::add(tx, new, caller)?;
    if rejected && finding::read(tx.sql(), &id)?.is_open() {
        finding::transition(tx, &id, finding::Event::Reject, &hub, now)?;
    }
    let after = if matches!(cur, Stage::Review { .. })
        && !finding::blocking_for(tx.sql(), &task)?.is_empty()
    {
        stage::transition(tx, &task, Event::Advance, &hub, now)?
    } else {
        cur
    };
    Ok((id, after))
}

/// The reviewer found nothing more in TASK's review: the stage goes on to its final review.
pub fn review_done(
    tx: &mut Tx<'_>,
    task: &str,
    caller: &Caller,
    now: f64,
) -> Result<Stage, Refused> {
    task_ent(tx.sql(), task)?;
    let cur = stage::ensure(tx, task, caller)?;
    // a minor finding stays open as a note: the review ends with it
    let open = finding::blocking_for(tx.sql(), task)?;
    if !open.is_empty() {
        return Err(Refused::Process(ProcessWhy::OpenFindings {
            count: open.len(),
        }));
    }
    if !matches!(cur, Stage::Review { .. }) {
        return Err(Refused::NoExit {
            kind: "stage",
            from: cur.word(),
            event: "review_done",
        });
    }
    let hub = lifecycle::hub();
    stage::transition(
        tx,
        task,
        Event::GateMet(
            GateName::ReviewClean,
            format!("review_done by {}", caller.actor),
        ),
        &hub,
        now,
    )?;
    stage::transition(tx, task, Event::Advance, &hub, now)?;
    // a final review whose branch is already green finishes now
    stage::settle(tx, task, &hub)
}

/// The project of a ruling: its task's, else its plan's, else the one its writer works in.
fn ruling_home(tx: &Tx<'_>, task: Option<&Ent>, plan: Option<&str>) -> Result<Home, Refused> {
    let plan = match (task, plan) {
        (None, Some(p)) => entity::by_id(tx.sql(), p)?,
        _ => None,
    };
    Ok(task
        .or(plan.as_ref())
        .map_or_else(|| crate::project::home_of_writer(tx), Home::like))
}

/// A ruling recorded; its id and, when it let a waiting round go on, the stage after it.
pub fn ruling(
    tx: &mut Tx<'_>,
    r: RulingIn,
    _caller: &Caller,
    now: f64,
) -> Result<(String, Option<Stage>), Refused> {
    for text in [&r.what, &r.why, &r.cost_if_wrong] {
        if text.trim().is_empty() {
            return Err(Refused::NoReason);
        }
    }
    let task = r
        .task
        .as_deref()
        .map(|t| task_ent(tx.sql(), t))
        .transpose()?;
    let id = format!(
        "ruling:{}",
        short(&format!(
            "{}\0{}\0{}\0{}",
            r.task.as_deref().unwrap_or(""),
            r.plan.as_deref().unwrap_or(""),
            r.what,
            r.why
        ))
    );
    if entity::by_id(tx.sql(), &id)?.is_none() {
        let rec = entity::create(
            tx,
            EntityNew {
                id: id.clone(),
                kind: "ruling".into(),
                home: ruling_home(tx, task.as_ref(), r.plan.as_deref())?,
                title: Some(runstav::text::one_line(&r.what, 200, false)),
                status: Some("done".into()),
                body: Some(format!(
                    "{}\n\nWhy: {}\n\nCost if wrong: {}",
                    r.what, r.why, r.cost_if_wrong
                )),
                priority: None,
                assignee: None,
                data: json!({
                    "task": r.task, "plan": r.plan, "what": r.what, "why": r.why,
                    "cost_if_wrong": r.cost_if_wrong,
                }),
                origin: Origin::Recorded,
                source: None,
            },
        )?;
        if let Some(t) = &task {
            crate::recorded::link(tx, rec.n, "relates", t.n, Origin::Recorded, None)?;
        }
    }
    let mut after = None;
    if let Some(t) = &task
        && matches!(
            stage::current(tx.sql(), &t.id)?.0,
            Stage::Waiting {
                on: stage::StageWait::Ruling(_),
                ..
            }
        )
    {
        after = Some(stage::transition(
            tx,
            &t.id,
            Event::Ruling(id.clone()),
            &lifecycle::hub(),
            now,
        )?);
    }
    Ok((id, after))
}

/// The brief of TASK (what an implementer is given): the task, the tasks it depends on, the rulings that touch it, its
/// open review findings, and the report contract.
pub fn brief(conn: &urdr::Connection, task: &str) -> Result<Value, Refused> {
    let e = task_ent(conn, task)?;
    let mut st = conn.prepare(
        "select d.id, d.title from link l join entity d on d.n = l.src \
         where l.kind = 'blocks' and l.dst = ?1 and l.tx_to = ?2 and d.retired_tx is null order by d.n",
    )?;
    let depends: Vec<Value> = st
        .query_map((e.n, urdr::graph::schema::SENTINEL), |r| {
            Ok(json!({"id": r.get::<_, String>(0)?, "title": r.get::<_, Option<String>>(1)?}))
        })?
        .collect::<Result<_, _>>()?;
    let mut st = conn.prepare(
        "select id, title, body from entity where kind = 'ruling' and retired_tx is null \
         and (json_extract(data, '$.task') = ?1 or json_extract(data, '$.plan') = ?2) order by n",
    )?;
    let plan = e.data["plan"].as_str().unwrap_or("").to_owned();
    let rulings: Vec<Value> = st
        .query_map((task, plan), |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "what": r.get::<_, Option<String>>(1)?,
                "text": r.get::<_, Option<String>>(2)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(json!({
        "task": e.id,
        "title": e.title,
        "text": e.body,
        "owned": strings(&e.data["owned"]),
        "depends": depends,
        "rulings": rulings,
        "findings": finding::open_rows(conn, task)?,
        "report": "end with work op=impl_report: status (done, done_with_concerns, needs_context or blocked), your commits, your concerns, the runs you made",
    }))
}
