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
    /// A session holds one task at a time.
    SessionBusy { task: String },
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
            ProcessWhy::SessionBusy { task } => {
                format!("this session holds {task}: one task at a time per implementer")
            }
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

/// The task's kind of work, read from its row.
pub fn kind_of(conn: &urdr::Connection, id: &str) -> Result<WorkKind, Refused> {
    let e = ent(conn, id)?;
    e.data["kind"]
        .as_str()
        .and_then(WorkKind::parse)
        .ok_or_else(|| Refused::Missing {
            kind: "stage",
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

fn fields(s: &Stage) -> Value {
    let _unbuilt = s;
    json!({})
}

fn of(v: &Value) -> Option<Stage> {
    let _unbuilt = v;
    None
}

/// Start the stage of task ID of KIND: the first stage of its table. Only the first start counts.
pub fn start(
    tx: &mut Tx<'_>,
    id: &str,
    kind: WorkKind,
    _caller: &Caller,
) -> Result<Stage, Refused> {
    let e = ent(tx.sql(), id)?;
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

/// Change the task's kind: a lighter kind is the user's call, recorded as an override.
pub fn set_kind(
    tx: &mut Tx<'_>,
    id: &str,
    kind: WorkKind,
    caller: &Caller,
) -> Result<WorkKind, Refused> {
    let _unbuilt = (tx, id, caller);
    Ok(kind)
}

/// Task ID after EVENT by CALLER at NOW, in TX: the one writer of its stage.
pub fn transition(
    tx: &mut Tx<'_>,
    id: &str,
    event: Event,
    caller: &Caller,
    now: f64,
) -> Result<Stage, Refused> {
    let _unbuilt = (event, caller, now);
    read(tx.sql(), id)
}

/// At the hub's start (read only): nothing is timed, so nothing moves.
pub fn on_start(_tx: &mut Tx<'_>, _now: f64) -> Result<usize, Refused> {
    Ok(0)
}

#[cfg(test)]
mod tests;
