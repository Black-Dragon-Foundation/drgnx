//! A task's process stage (work tracking §5.13, "Kinds of work, and the stages each needs"): one state type, one writer
//! ([`transition`]). The kind of work (`trivial`, `bugfix`, `feature`, `design`) says which stages a task goes through;
//! a gate is a fact only the hub records (a red run, a green run, the mutations, a spec the user approved), and an
//! `Advance` is refused with the gate it lacks.
//!
//! Store: the task's `data.stage` (the stage's word and its fields, flat), `data.stage_gates` (each gate met, with the
//! evidence that met it), `data.kind` and `data.kind_override`, and `data.stage_failed` (failed fixes). The task's own
//! `status` is the task lifecycle's and is not touched here.
//!
//! Restart story: every stage is at rest. A `Waiting` stage keeps what it waits on (a question's ask, a ruling, an
//! architecture question) and the stage it returns to; it waits on the user or the controller with no bound. A restart
//! reads the rows and changes nothing ([`on_start`]).

use serde_json::{Value, json};
use urdr::graph::Tx;
use urdr::graph::entity::{self, Changes, Ent};

pub use saga::record::{Tier, WorkKind};

use super::{Exit, Refused};
use crate::scope::Caller;

/// A gate: a fact the hub records before a stage may be left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateName {
    SpecApproved,
    PlanApproved,
    Red,
    Green,
    Mutations,
    ReviewClean,
    FindingsClosed,
    BranchGreen,
}

impl GateName {
    pub const ALL: [GateName; 8] = [
        GateName::SpecApproved,
        GateName::PlanApproved,
        GateName::Red,
        GateName::Green,
        GateName::Mutations,
        GateName::ReviewClean,
        GateName::FindingsClosed,
        GateName::BranchGreen,
    ];

    pub fn word(self) -> &'static str {
        match self {
            GateName::SpecApproved => "spec_approved",
            GateName::PlanApproved => "plan_approved",
            GateName::Red => "red",
            GateName::Green => "green",
            GateName::Mutations => "mutations",
            GateName::ReviewClean => "review_clean",
            GateName::FindingsClosed => "findings_closed",
            GateName::BranchGreen => "branch_green",
        }
    }

    pub fn parse(word: &str) -> Option<GateName> {
        GateName::ALL.into_iter().find(|g| g.word() == word)
    }
}

/// What a waiting stage waits on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StageWait {
    Gate(GateName),
    /// An `ask_user` or `escalate` about the task, by the ask's id.
    Question(String),
    /// The controller's ruling on round N.
    Ruling(u8),
    /// The third failed fix: an architecture question to the user.
    Architecture {
        failed_fixes: u8,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stage {
    Brainstorm,
    Spec,
    Plan,
    Debug,
    Build,
    Review { round: u8 },
    Fix { round: u8, tier: Tier, fresh: bool },
    FinalReview,
    Finish,
    Waiting { on: StageWait, back_to: Box<Stage> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// Leave the stage by its exit; refused with the gate it lacks.
    Advance,
    /// The hub records that GATE is met, with the evidence's id.
    GateMet(GateName, String),
    /// A question about the task was asked (the ask's id): the stage waits.
    Asked(String),
    /// The question was answered: the stage goes on.
    Answered,
    /// The user waives GATE.
    Override { by_user: String, gate: GateName },
    /// The user approves the task's spec or plan: GATE is `SpecApproved` or `PlanApproved`, never a run's gate.
    Approved { by_user: String, gate: GateName },
    /// A fix commit was followed by a red run.
    FixFailed,
    /// The controller ruled on a waiting round (the ruling's id).
    Ruling(String),
    /// The process ends (the user's or the hub's call).
    Stop,
}

impl Event {
    pub fn word(&self) -> &'static str {
        match self {
            Event::Advance => "advance",
            Event::GateMet(..) => "gate_met",
            Event::Asked(_) => "asked",
            Event::Answered => "answered",
            Event::Override { .. } => "override",
            Event::Approved { .. } => "approved",
            Event::FixFailed => "fix_failed",
            Event::Ruling(_) => "ruling",
            Event::Stop => "stop",
        }
    }
}

/// The most fix rounds a task has: a sixth is the controller's ruling.
pub const MAX_ROUNDS: u8 = 5;

/// Why a process write (a dispatch, a claim) is refused: typed, so a view and a test can say it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProcessWhy {
    /// A dispatch names no model tier: an omitted one takes the session's.
    NoTier,
    /// The task has no process stage yet.
    NoStage,
    /// The task's stage takes no dispatch.
    NotDispatchable { stage: &'static str },
    /// The dispatch's round is not the stage's.
    WrongRound { stage: u8, asked: u8 },
    /// Rounds one to three go to the implementer the task has.
    NotTheImplementer { implementer: String },
    /// Rounds four and five go to a fresh implementer.
    NotFresh { implementer: String },
    /// Rounds four and five go one tier up.
    TierTooLow { needs: Tier },
    /// Another dispatched task of the same wave owns paths this one owns.
    Overlap { with: String, path: String },
    /// Round N waits for the controller's ruling.
    NeedsRuling { round: u8 },
    /// A review is not done while findings are open.
    OpenFindings { count: usize },
    /// A task with steps and no test of its own ends when its steps have.
    OpenSteps { open: usize },
}

impl ProcessWhy {
    pub fn text(&self) -> String {
        match self {
            ProcessWhy::NoTier => "a dispatch names its model tier (mechanical, standard or capable): an omitted tier takes the session's".into(),
            ProcessWhy::NoStage => "the task has no process stage yet".into(),
            ProcessWhy::NotDispatchable { stage } => {
                format!("a task in its {stage} stage takes no dispatch (build and fix rounds do)")
            }
            ProcessWhy::WrongRound { stage, asked } => {
                format!("the task is in fix round {stage}, not round {asked}")
            }
            ProcessWhy::NotTheImplementer { implementer } => format!(
                "rounds one to three go to the implementer of the task: session {implementer}"
            ),
            ProcessWhy::NotFresh { implementer } => format!(
                "rounds four and five go to a fresh implementer, not session {implementer}"
            ),
            ProcessWhy::TierTooLow { needs } => {
                format!("rounds four and five go to tier {} or above", needs.word())
            }
            ProcessWhy::Overlap { with, path } => format!(
                "{with} of the same wave owns {path}: two implementers may run at once only on tasks with no owned path in common"
            ),
            ProcessWhy::OpenFindings { count } => format!(
                "{count} review finding(s) are still open: a fix round closes them, or a ruling does"
            ),
            ProcessWhy::OpenSteps { open: 0 } => "no step of this task is done: with no test of its own it ends with its steps".into(),
            ProcessWhy::OpenSteps { open } => format!(
                "{open} step(s) of this task are not ended: with no test of its own it ends with its steps"
            ),
            ProcessWhy::NeedsRuling { round } => format!(
                "round {round} needs the controller's ruling first: record it with work op=ruling (the task, what, why, cost if wrong)"
            ),
        }
    }
}

/// The exits. A stage not named for an event has none.
pub const EXITS: &[Exit] = &[];

impl Stage {
    pub fn word(&self) -> &'static str {
        match self {
            Stage::Brainstorm => "brainstorm",
            Stage::Spec => "spec",
            Stage::Plan => "plan",
            Stage::Debug => "debug",
            Stage::Build => "build",
            Stage::Review { .. } => "review",
            Stage::Fix { .. } => "fix",
            Stage::FinalReview => "final_review",
            Stage::Finish => "finish",
            Stage::Waiting { .. } => "waiting",
        }
    }
}

/// The stage a task of KIND starts in.
pub fn initial(kind: WorkKind) -> Stage {
    match kind {
        WorkKind::Trivial => Stage::Build,
        WorkKind::Bugfix => Stage::Debug,
        WorkKind::Feature => Stage::Plan,
        WorkKind::Design => Stage::Brainstorm,
    }
}

fn ent(conn: &urdr::Connection, id: &str) -> Result<Ent, Refused> {
    entity::by_id(conn, id)?
        .filter(|e| e.kind == "task" && e.retired_tx.is_none())
        .ok_or_else(|| Refused::Missing {
            kind: "task",
            id: id.to_owned(),
        })
}

/// The task's stage, read from its row.
pub fn read(conn: &urdr::Connection, id: &str) -> Result<Stage, Refused> {
    let e = ent(conn, id)?;
    of(&e.data["stage"]).ok_or_else(|| Refused::Missing {
        kind: "stage",
        id: id.to_owned(),
    })
}

/// The kind that a task is when nothing has set it: the one it says (`data.kind`), else the one its text says
/// (`**Kind:**`), else a feature.
fn kind_said(e: &Ent) -> WorkKind {
    e.data["kind"]
        .as_str()
        .and_then(WorkKind::parse)
        .or_else(|| saga::record::kind_of_text(e.body.as_deref().unwrap_or("")))
        .unwrap_or(WorkKind::Feature)
}

/// Where the task stands, and its kind. A task with no stage (one made by hand) is at the first stage of its kind:
/// the stage that [`ensure`] starts. Nothing is written.
pub fn current(conn: &urdr::Connection, id: &str) -> Result<(Stage, WorkKind), Refused> {
    let e = ent(conn, id)?;
    let kind = kind_said(&e);
    Ok((of(&e.data["stage"]).unwrap_or_else(|| initial(kind)), kind))
}

/// The gates the task has met, with their evidence.
pub fn gates_met(conn: &urdr::Connection, id: &str) -> Result<Vec<(GateName, String)>, Refused> {
    let e = ent(conn, id)?;
    Ok(e.data["stage_gates"]
        .as_object()
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| Some((GateName::parse(k)?, v.as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default())
}

const KEYS: &[&str] = &[
    "word",
    "round",
    "tier",
    "fresh",
    "on",
    "arg",
    "back",
    "back_round",
    "back_tier",
    "back_fresh",
];

/// The stored fields of a stage that is not a wait.
fn plain_fields(s: &Stage) -> Value {
    match s {
        Stage::Review { round } => json!({"word": "review", "round": round}),
        Stage::Fix { round, tier, fresh } => {
            json!({"word": "fix", "round": round, "tier": tier.word(), "fresh": fresh})
        }
        other => json!({"word": other.word()}),
    }
}

fn fields(s: &Stage) -> Value {
    let Stage::Waiting { on, back_to } = s else {
        return plain_fields(s);
    };
    let (on, arg) = match on {
        StageWait::Gate(g) => ("gate", json!(g.word())),
        StageWait::Question(a) => ("question", json!(a)),
        StageWait::Ruling(n) => ("ruling", json!(n)),
        StageWait::Architecture { failed_fixes } => ("architecture", json!(failed_fixes)),
    };
    let b = plain_fields(back_to);
    json!({
        "word": "waiting", "on": on, "arg": arg,
        "back": b["word"], "back_round": b["round"], "back_tier": b["tier"], "back_fresh": b["fresh"],
    })
}

/// A stage that is not a wait from its stored WORD, ROUND, TIER and FRESH.
fn plain(word: &str, round: &Value, tier: &Value, fresh: &Value) -> Option<Stage> {
    let round = || round.as_u64().and_then(|r| u8::try_from(r).ok());
    Some(match word {
        "brainstorm" => Stage::Brainstorm,
        "spec" => Stage::Spec,
        "plan" => Stage::Plan,
        "debug" => Stage::Debug,
        "build" => Stage::Build,
        "review" => Stage::Review { round: round()? },
        "fix" => Stage::Fix {
            round: round()?,
            tier: Tier::parse(tier.as_str()?)?,
            fresh: fresh.as_bool()?,
        },
        "final_review" => Stage::FinalReview,
        "finish" => Stage::Finish,
        _ => return None,
    })
}

fn of(v: &Value) -> Option<Stage> {
    let word = v["word"].as_str()?;
    if word != "waiting" {
        return plain(word, &v["round"], &v["tier"], &v["fresh"]);
    }
    let arg = &v["arg"];
    let on = match v["on"].as_str()? {
        "gate" => StageWait::Gate(GateName::parse(arg.as_str()?)?),
        "question" => StageWait::Question(arg.as_str()?.to_owned()),
        "ruling" => StageWait::Ruling(u8::try_from(arg.as_u64()?).ok()?),
        "architecture" => StageWait::Architecture {
            failed_fixes: u8::try_from(arg.as_u64()?).ok()?,
        },
        _ => return None,
    };
    let back_to = plain(
        v["back"].as_str()?,
        &v["back_round"],
        &v["back_tier"],
        &v["back_fresh"],
    )?;
    Some(Stage::Waiting {
        on,
        back_to: Box::new(back_to),
    })
}

/// Start the stage of task ID of KIND: the first stage of its table. Only the first start counts: a task that has a
/// stage keeps it.
pub fn start(
    tx: &mut Tx<'_>,
    id: &str,
    kind: WorkKind,
    _caller: &Caller,
) -> Result<Stage, Refused> {
    let e = ent(tx.sql(), id)?;
    if let Some(s) = of(&e.data["stage"]) {
        return Ok(s);
    }
    let first = initial(kind);
    entity::update(
        tx,
        e.n,
        None,
        Changes {
            data_patch: Some(json!({
                "kind": kind.word(),
                "stage": super::state_patch(KEYS, fields(&first)),
            })),
            ..Changes::default()
        },
    )?;
    Ok(first)
}

/// The task's stage, started now when it has none, of the kind that [`current`] reads.
pub fn ensure(tx: &mut Tx<'_>, id: &str, caller: &Caller) -> Result<Stage, Refused> {
    let e = ent(tx.sql(), id)?;
    if let Some(s) = of(&e.data["stage"]) {
        return Ok(s);
    }
    start(tx, id, kind_said(&e), caller)
}

fn rank(k: WorkKind) -> u8 {
    match k {
        WorkKind::Trivial => 0,
        WorkKind::Bugfix => 1,
        WorkKind::Feature => 2,
        WorkKind::Design => 3,
    }
}

/// Change the task's kind: a lighter kind is the user's call, recorded as an override; a heavier one is anyone's.
pub fn set_kind(
    tx: &mut Tx<'_>,
    id: &str,
    kind: WorkKind,
    caller: &Caller,
) -> Result<WorkKind, Refused> {
    let e = ent(tx.sql(), id)?;
    let was = e.data["kind"]
        .as_str()
        .and_then(WorkKind::parse)
        .ok_or_else(|| Refused::Missing {
            kind: "stage",
            id: id.to_owned(),
        })?;
    let lighter = rank(kind) < rank(was);
    if lighter && caller.class != urdr::graph::Class::User {
        return Err(Refused::UserOnly { event: "set_kind" });
    }
    let mut patch = json!({"kind": kind.word()});
    if lighter {
        patch["kind_override"] = json!({"by": caller.actor, "from": was.word(), "to": kind.word()});
    }
    entity::update(
        tx,
        e.n,
        None,
        Changes {
            data_patch: Some(patch),
            ..Changes::default()
        },
    )?;
    Ok(kind)
}

/// The tier of the task's model: its plan's `**Tier:**`, else standard.
fn base_tier(e: &Ent) -> Tier {
    e.data["model_tier"]
        .as_str()
        .and_then(Tier::parse)
        .unwrap_or(Tier::Standard)
}

/// The stage of fix round ROUND of the task E: rounds four and five go one tier up and to a fresh implementer.
fn fix_stage(e: &Ent, round: u8) -> Stage {
    let late = round > 3;
    let tier = base_tier(e);
    Stage::Fix {
        round,
        tier: if late { tier.up() } else { tier },
        fresh: late,
    }
}

/// Write the stage TO of the task E, and EXTRA (a patch of the task's other data).
fn set(tx: &mut Tx<'_>, e: &Ent, to: &Stage, mut extra: Value) -> Result<(), Refused> {
    extra["stage"] = super::state_patch(KEYS, fields(to));
    entity::update(
        tx,
        e.n,
        None,
        Changes {
            data_patch: Some(extra),
            ..Changes::default()
        },
    )?;
    Ok(())
}

/// The number of the newest run linked to the task E: a green run of a fix round is a later one.
fn run_floor(tx: &Tx<'_>, e: &Ent) -> Result<i64, Refused> {
    Ok(tx.sql().query_row(
        "select coalesce(max(l.src), 0) from link l join entity r on r.n = l.src \
         where l.dst = ?1 and l.kind = 'ran_for' and l.tx_to = ?2 and r.kind = 'run'",
        (e.n, urdr::graph::schema::SENTINEL),
        |r| r.get(0),
    )?)
}

fn has(e: &Ent, g: GateName) -> bool {
    e.data["stage_gates"][g.word()].is_string()
}

fn need(e: &Ent, g: GateName) -> Result<(), Refused> {
    if has(e, g) {
        Ok(())
    } else {
        Err(Refused::Gate(g))
    }
}

// ---- a plan's approval and its steps ----------------------------------------------------------------------------

/// Between a plan's approval of a step and the step's text in the gate's evidence.
const TEXT_MARK: &str = ", text ";

/// The digest of what the user approves in the step E: its title, its text without status lines and done ticks, its
/// interfaces and steps, and the mutations its plan has for it.
fn step_text(conn: &urdr::Connection, e: &Ent) -> Result<String, Refused> {
    use sha1::{Digest, Sha1};
    let mut h = Sha1::new();
    let mut add = |s: &str| {
        h.update(s.as_bytes());
        h.update([0]);
    };
    add(e.title.as_deref().unwrap_or(""));
    let bodies = [e.body.as_deref(), e.data["body"].as_str()];
    for line in bodies.iter().flatten().flat_map(|b| b.lines()) {
        let line = line.trim_end();
        if !line.is_empty() && !line.trim_start().starts_with("**Status:**") {
            add(&line
                .replacen("- [x]", "- [ ]", 1)
                .replacen("- [X]", "- [ ]", 1));
        }
    }
    add(e.data["interfaces"].as_str().unwrap_or(""));
    for s in e.data["steps"].as_array().into_iter().flatten() {
        add(s["text"].as_str().unwrap_or(""));
    }
    let bare = |s: &str| s.trim().trim_start_matches("Task").trim().to_owned();
    let number = bare(e.data["number"].as_str().unwrap_or(""));
    let mut st = conn.prepare(
        "select p.data from link l join entity p on p.n = l.src \
         where l.dst = ?1 and l.kind = 'parent_of' and l.tx_to = ?2 and p.kind = 'plan' and p.retired_tx is null \
         order by p.n",
    )?;
    let plans: Vec<String> = st
        .query_map((e.n, urdr::graph::schema::SENTINEL), |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for data in plans {
        let data: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
        for m in data["mutations"].as_array().into_iter().flatten() {
            if bare(m["task"].as_str().unwrap_or("")) == number {
                for k in ["m", "mutation", "row"] {
                    add(m[k].as_str().unwrap_or(""));
                }
            }
        }
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Refused when a plan's approval of E was of another text than E has now: a changed step needs a new yes.
fn plan_kept(conn: &urdr::Connection, e: &Ent) -> Result<(), Refused> {
    let Some((_, said)) = e.data["stage_gates"][GateName::PlanApproved.word()]
        .as_str()
        .and_then(|v| v.split_once(TEXT_MARK))
    else {
        return Ok(());
    };
    if said.trim_end_matches(')') == step_text(conn, e)? {
        Ok(())
    } else {
        Err(Refused::Gate(GateName::PlanApproved))
    }
}

/// The child tasks of E that are not ended, and those done: none when E has no child task or has a test of its own.
fn steps_of(conn: &urdr::Connection, e: &Ent) -> Result<Option<(usize, usize)>, Refused> {
    if !saga::record::red_rows_of(e.body.as_deref().unwrap_or("")).is_empty() {
        return Ok(None);
    }
    let mut st = conn.prepare(
        "select coalesce(t.status, '') from link l join entity t on t.n = l.dst \
         where l.src = ?1 and l.kind = 'parent_of' and l.tx_to = ?2 and t.kind = 'task' and t.retired_tx is null",
    )?;
    let all: Vec<String> = st
        .query_map((e.n, urdr::graph::schema::SENTINEL), |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    if all.is_empty() {
        return Ok(None);
    }
    let done = |s: &String| matches!(s.as_str(), "done" | "accepted");
    let open = all
        .iter()
        .filter(|s| !done(s) && !matches!(s.as_str(), "dropped" | "superseded"))
        .count();
    Ok(Some((open, all.iter().filter(|s| done(s)).count())))
}

/// Whether the task ID ends with its steps, not with runs of its own.
pub fn ends_by_steps(conn: &urdr::Connection, id: &str) -> Result<bool, Refused> {
    Ok(steps_of(conn, &ent(conn, id)?)?.is_some())
}

/// The task E comes into a plan: an approval it had before was not of that plan.
pub fn forget_approval(tx: &mut Tx<'_>, e: &Ent) -> Result<(), Refused> {
    if has(e, GateName::PlanApproved) {
        entity::update(
            tx,
            e.n,
            None,
            Changes {
                data_patch: Some(json!({"stage_gates": {GateName::PlanApproved.word(): null}})),
                ..Changes::default()
            },
        )?;
    }
    Ok(())
}

/// The user BY_USER approves the plan PLAN: each open step it has now has `plan_approved` for the text it has now. The
/// stage of the last step is the answer.
pub fn approve_plan(
    tx: &mut Tx<'_>,
    plan: &str,
    by_user: &str,
    caller: &Caller,
) -> Result<Stage, Refused> {
    let p = entity::by_id(tx.sql(), plan)?
        .filter(|e| e.kind == "plan" && e.retired_tx.is_none())
        .ok_or_else(|| Refused::Missing {
            kind: "plan",
            id: plan.to_owned(),
        })?;
    let steps: Vec<String> = {
        let mut st = tx.sql().prepare(
            "select t.id from link l join entity t on t.n = l.dst \
             where l.src = ?1 and l.kind = 'parent_of' and l.tx_to = ?2 and t.kind = 'task' \
             and t.retired_tx is null and coalesce(t.status, '') not in ('done', 'accepted', 'dropped', 'superseded') \
             order by t.n",
        )?;
        st.query_map((p.n, urdr::graph::schema::SENTINEL), |r| r.get(0))?
            .collect::<Result<_, _>>()?
    };
    let mut last = None;
    for id in steps {
        ensure(tx, &id, caller)?;
        let text = step_text(tx.sql(), &ent(tx.sql(), &id)?)?;
        let yes = Event::Approved {
            by_user: format!("{by_user} (plan {plan}{TEXT_MARK}{text})"),
            gate: GateName::PlanApproved,
        };
        transition(tx, &id, yes, caller, 0.0)?;
        last = Some(settle(tx, &id, &super::hub())?);
    }
    last.ok_or_else(|| Refused::BadTarget {
        what: "plan with an open step",
        id: plan.to_owned(),
    })
}

/// The question to the user a third failed fix asks: an `ask` card about the task.
fn ask_architecture(tx: &mut Tx<'_>, e: &Ent) -> Result<(), Refused> {
    let title = format!(
        "{}: three fixes failed in a row: is the design wrong?",
        e.title.as_deref().unwrap_or(&e.id)
    );
    crate::write::cards::card_create(
        tx,
        crate::write::cards::NewCard {
            task: Some(e.id.clone()),
            kind: Some("ask".into()),
            title: Some(runstav::text::one_line(&title, 200, false)),
            ..Default::default()
        },
        tx.at(),
    )
    .map_err(|err| Refused::Store(urdr::graph::WriteError::Refused(err.to_string())))?;
    Ok(())
}

/// Queue the merge of the task E, when its record names the branch (`data.git`: repo, branch, head, target): a target
/// that is a release line or `main` only.
fn queue_merge(tx: &mut Tx<'_>, e: &Ent, caller: &Caller) -> Result<(), Refused> {
    let g = &e.data["git"];
    let text = |k: &str| g[k].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    let (Some(repo), Some(branch), Some(head), Some(target)) =
        (text("repo"), text("branch"), text("head"), text("target"))
    else {
        return Ok(());
    };
    if target != "main" && !target.starts_with("rel/") {
        return Ok(());
    }
    crate::write::merges::add(
        tx,
        caller,
        crate::write::merges::NewMerge {
            repo,
            branch,
            head,
            target: target.clone(),
            tasks: vec![e.id.clone()],
            waits_for: Vec::new(),
        },
        &[target],
    )?;
    Ok(())
}

/// Leave the stage CUR by its exit: the next stage, or the gate that is not met.
fn advance(
    tx: &mut Tx<'_>,
    e: &Ent,
    cur: &Stage,
    kind: WorkKind,
    caller: &Caller,
) -> Result<Stage, Refused> {
    use GateName::*;
    let noexit = || Refused::NoExit {
        kind: "stage",
        from: cur.word(),
        event: "advance",
    };
    let to = match cur {
        Stage::Brainstorm => Stage::Spec,
        Stage::Spec => {
            need(e, SpecApproved)?;
            Stage::Plan
        }
        Stage::Plan => {
            need(e, PlanApproved)?;
            plan_kept(tx.sql(), e)?;
            Stage::Build
        }
        Stage::Debug => {
            need(e, Red)?;
            Stage::Build
        }
        Stage::Build => {
            plan_kept(tx.sql(), e)?;
            match (steps_of(tx.sql(), e)?, kind) {
                (Some((0, done)), _) if done > 0 => Stage::Finish,
                (Some((open, _)), _) => {
                    return Err(Refused::Process(ProcessWhy::OpenSteps { open }));
                }
                (None, WorkKind::Trivial) => {
                    need(e, Green)?;
                    Stage::Finish
                }
                (None, WorkKind::Bugfix) => {
                    need(e, Green)?;
                    Stage::Review { round: 1 }
                }
                (None, WorkKind::Feature | WorkKind::Design) => {
                    for g in [Red, Green, Mutations] {
                        need(e, g)?;
                    }
                    Stage::Review { round: 1 }
                }
            }
        }
        Stage::Review { round } => {
            // a minor finding stays a note: only the critical and important ones start a fix round
            if super::finding::blocking_for(tx.sql(), &e.id)?.is_empty() {
                need(e, ReviewClean)?;
                Stage::FinalReview
            } else if *round > MAX_ROUNDS {
                Stage::Waiting {
                    on: StageWait::Ruling(*round),
                    back_to: Box::new(cur.clone()),
                }
            } else {
                fix_stage(e, *round)
            }
        }
        Stage::Fix { round, .. } => {
            need(e, Green)?;
            Stage::Review { round: round + 1 }
        }
        Stage::FinalReview => {
            if !has(e, FindingsClosed) && !super::finding::blocking_for(tx.sql(), &e.id)?.is_empty()
            {
                return Err(Refused::Gate(FindingsClosed));
            }
            plan_kept(tx.sql(), e)?;
            need(e, BranchGreen)?;
            Stage::Finish
        }
        Stage::Finish | Stage::Waiting { .. } => return Err(noexit()),
    };
    let mut extra = json!({});
    if matches!(to, Stage::Fix { .. }) {
        // a new fix round needs its own green run, and its own clean review
        extra["stage_gates"] = json!({"green": null, "review_clean": null});
        extra["green_floor"] = json!(run_floor(tx, e)?);
    }
    if matches!(cur, Stage::Fix { .. }) {
        extra["stage_failed"] = Value::Null;
    }
    set(tx, e, &to, extra)?;
    if to == Stage::Finish {
        queue_merge(tx, e, caller)?;
    }
    Ok(to)
}

fn write_gate(tx: &mut Tx<'_>, e: &Ent, g: GateName, evidence: &str) -> Result<(), Refused> {
    entity::update(
        tx,
        e.n,
        None,
        Changes {
            data_patch: Some(json!({"stage_gates": {g.word(): evidence}})),
            ..Changes::default()
        },
    )?;
    Ok(())
}

/// Task ID after EVENT by CALLER at NOW, in TX: the one writer of its stage.
pub fn transition(
    tx: &mut Tx<'_>,
    id: &str,
    event: Event,
    caller: &Caller,
    _now: f64,
) -> Result<Stage, Refused> {
    let e = ent(tx.sql(), id)?;
    let missing = || Refused::Missing {
        kind: "stage",
        id: id.to_owned(),
    };
    let cur = of(&e.data["stage"]).ok_or_else(missing)?;
    let kind = e.data["kind"]
        .as_str()
        .and_then(WorkKind::parse)
        .ok_or_else(missing)?;
    let noexit = |c: &Stage| Refused::NoExit {
        kind: "stage",
        from: c.word(),
        event: event.word(),
    };
    match &event {
        Event::GateMet(g, evidence) => {
            if caller.class != urdr::graph::Class::System {
                return Err(Refused::NotOwner {
                    owner: "the hub (a gate is the hub's record of its own runs)".into(),
                });
            }
            write_gate(tx, &e, *g, evidence)?;
            Ok(cur)
        }
        Event::Override { by_user, gate } => {
            if caller.class != urdr::graph::Class::User {
                return Err(Refused::UserOnly { event: "override" });
            }
            write_gate(tx, &e, *gate, &format!("waived by {by_user}"))?;
            Ok(cur)
        }
        Event::Approved { by_user, gate } => {
            if caller.class != urdr::graph::Class::User {
                return Err(Refused::UserOnly { event: "approved" });
            }
            if !matches!(gate, GateName::SpecApproved | GateName::PlanApproved) {
                return Err(Refused::BadTarget {
                    what: "approval (a spec or a plan)",
                    id: gate.word().to_owned(),
                });
            }
            write_gate(tx, &e, *gate, &format!("approved by {by_user}"))?;
            Ok(cur)
        }
        Event::Stop => {
            if cur != Stage::Finish {
                set(tx, &e, &Stage::Finish, json!({}))?;
            }
            Ok(Stage::Finish)
        }
        Event::Asked(ask) => match &cur {
            Stage::Finish | Stage::Waiting { .. } => Err(noexit(&cur)),
            _ => {
                let to = Stage::Waiting {
                    on: StageWait::Question(ask.clone()),
                    back_to: Box::new(cur),
                };
                set(tx, &e, &to, json!({}))?;
                Ok(to)
            }
        },
        Event::Answered => match &cur {
            Stage::Waiting { on, back_to } if !matches!(on, StageWait::Ruling(_)) => {
                let to = (**back_to).clone();
                set(tx, &e, &to, json!({}))?;
                Ok(to)
            }
            _ => Err(noexit(&cur)),
        },
        Event::Ruling(_) => match &cur {
            Stage::Waiting {
                on: StageWait::Ruling(n),
                ..
            } => {
                let to = fix_stage(&e, *n);
                let extra = json!({
                    "stage_gates": {"green": null, "review_clean": null},
                    "green_floor": run_floor(tx, &e)?,
                });
                set(tx, &e, &to, extra)?;
                Ok(to)
            }
            _ => Err(noexit(&cur)),
        },
        Event::FixFailed => match &cur {
            Stage::Fix { .. } => {
                let failed = e.data["stage_failed"].as_u64().unwrap_or(0) + 1;
                if failed >= 3 {
                    let to = Stage::Waiting {
                        on: StageWait::Architecture { failed_fixes: 3 },
                        back_to: Box::new(cur),
                    };
                    ask_architecture(tx, &e)?;
                    set(tx, &e, &to, json!({"stage_failed": null}))?;
                    Ok(to)
                } else {
                    set(tx, &e, &cur, json!({"stage_failed": failed}))?;
                    Ok(cur)
                }
            }
            _ => Err(noexit(&cur)),
        },
        Event::Advance => advance(tx, &e, &cur, kind, caller),
    }
}

/// Move task ID on from each stage that only gates decide (brainstorm, spec, plan, debug, final review) while its gates
/// are met, and answer the stage it rests in. Build, review and fix move by their own records (a report, a finding, a
/// review's end), never here. A brainstorm moves on only once the spec is approved. Called by the writers that record a
/// gate (the hub's run gates, the user's approval) and by the process tools after their own move.
pub fn settle(tx: &mut Tx<'_>, id: &str, caller: &Caller) -> Result<Stage, Refused> {
    let mut cur = read(tx.sql(), id)?;
    loop {
        let e = ent(tx.sql(), id)?;
        let moves = match cur {
            Stage::Brainstorm => has(&e, GateName::SpecApproved),
            Stage::Spec | Stage::Plan | Stage::Debug | Stage::FinalReview => true,
            _ => false,
        };
        if !moves {
            return Ok(cur);
        }
        let kind = e.data["kind"]
            .as_str()
            .and_then(WorkKind::parse)
            .ok_or_else(|| Refused::Missing {
                kind: "stage",
                id: id.to_owned(),
            })?;
        match advance(tx, &e, &cur, kind, caller) {
            Ok(to) => cur = to,
            // a gate not met yet: the stage rests here
            Err(Refused::Gate(_)) => return Ok(cur),
            Err(other) => return Err(other),
        }
    }
}

/// At the hub's start (read only): nothing is timed, so nothing moves.
pub fn on_start(_tx: &mut Tx<'_>, _now: f64) -> Result<usize, Refused> {
    Ok(0)
}

#[cfg(test)]
mod tests;
