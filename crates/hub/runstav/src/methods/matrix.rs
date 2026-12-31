//! The permissions matrix's vocabulary and its methods (agent system part 1, Task 0; `docs/guide/security.md`, "The
//! permissions matrix").  The words are the wire's: `norn::matrix` (Task 3) builds presets, combination and narrowing
//! on these types, the hub's gate (Task 12) checks with them, and the editor's `agents-matrix` setting (Task 13)
//! names actions by [`Action::id`], exactly as the schema in the registry's JSON spells them.

use super::graph::ParsedId;
use super::{invalid, method};
use crate::registry::Method;
use crate::types::{AbsPath, Bounded, Hex64, Text, null_as_empty};
use crate::wire::Error;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// A row of the matrix: one thing an agent may do.  `unsandboxed`, `user.private` and `accept-level.change` are Never
/// in every column of every preset and no override changes them; `browser.private` is at most Ask, whatever a layer
/// says.
///
/// The browser rows: `browser` is the in-sandbox browser itself (its relay ports, its host and the CDP endpoint; its
/// network only the session's own local servers), `browser.web` lets that browser reach any public site on ports 80
/// and 443, and `browser.private` lets it reach the private targets a grant names.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize, Serialize, JsonSchema,
)]
pub enum Action {
    #[serde(rename = "agents.start")]
    AgentsStart,
    #[serde(rename = "agents.model")]
    AgentsModel,
    #[serde(rename = "agents.control")]
    AgentsControl,
    #[serde(rename = "graph.change")]
    GraphChange,
    #[serde(rename = "task.done")]
    TaskDone,
    #[serde(rename = "spend")]
    Spend,
    #[serde(rename = "spend.over")]
    SpendOver,
    #[serde(rename = "code.read")]
    CodeRead,
    #[serde(rename = "code.edit")]
    CodeEdit,
    // a command that is not a plain read; a manager's and a worker's is never wider than their `code.edit`
    #[serde(rename = "command.run")]
    CommandRun,
    #[serde(rename = "commit")]
    Commit,
    #[serde(rename = "merge.integration")]
    MergeIntegration,
    #[serde(rename = "push.ci")]
    PushCi,
    #[serde(rename = "push.main")]
    PushMain,
    #[serde(rename = "code.ci-config")]
    CodeCiConfig,
    #[serde(rename = "machines")]
    Machines,
    #[serde(rename = "job.container")]
    JobContainer,
    // a job names keys: they reach the job's own process only, and only names on the project's
    // `runners.job-keys` list (a plain comment: a doc comment on one variant makes the schema a `oneOf`)
    #[serde(rename = "job.keys")]
    JobKeys,
    // the job controls (batch 10): a queued job placed on a machine, started past a soft hold, a project's send mode
    // set, and a job given the `urgent` priority; and the runner controls: this machine's switches, a runner benched
    // or unbenched. The user's own connection is always allowed; an agent's session goes through these rows.
    #[serde(rename = "job.move")]
    JobMove,
    #[serde(rename = "job.force")]
    JobForce,
    #[serde(rename = "job.send-mode")]
    JobSendMode,
    #[serde(rename = "job.urgent")]
    JobUrgent,
    #[serde(rename = "runner.switch")]
    RunnerSwitch,
    #[serde(rename = "runner.bench")]
    RunnerBench,
    #[serde(rename = "network")]
    Network,
    #[serde(rename = "browser")]
    Browser,
    #[serde(rename = "browser.web")]
    BrowserWeb,
    #[serde(rename = "browser.private")]
    BrowserPrivate,
    #[serde(rename = "unsandboxed")]
    Unsandboxed,
    #[serde(rename = "settings.change")]
    SettingsChange,
    #[serde(rename = "user.private")]
    UserPrivate,
    #[serde(rename = "chat.project-read")]
    ChatProjectRead,
    #[serde(rename = "plugin.abilities")]
    PluginAbilities,
    #[serde(rename = "chat.project-edit")]
    ChatProjectEdit,
    #[serde(rename = "huddles")]
    Huddles,
    // the debugger's rows (graphical debugging spec §19.5): reading the user's sessions and runs, probes and
    // breakpoints of the agent's own there, sealed forks, and, in the user's live process, evaluating or setting
    // values and stepping
    #[serde(rename = "debug.read")]
    DebugRead,
    #[serde(rename = "debug.probe")]
    DebugProbe,
    #[serde(rename = "debug.fork")]
    DebugFork,
    #[serde(rename = "debug.live-eval")]
    DebugLiveEval,
    #[serde(rename = "debug.drive")]
    DebugDrive,
    #[serde(rename = "debug.run")]
    DebugRun,
    // acceptance (editing-model spec §4.3): accepting a stream's events onto a real branch, and changing a task's or an
    // agent's acceptance level (off, auto when green, full auto), which only the user does
    #[serde(rename = "stream.accept")]
    StreamAccept,
    #[serde(rename = "accept-level.change")]
    AcceptLevelChange,
    // the UI's agent API (living-document UI spec §11): reading the editor's panes as typed objects and following them,
    // and running the commands of an object (the commands an agent may run are the ones this row allows)
    #[serde(rename = "ui.read")]
    UiRead,
    #[serde(rename = "ui.run")]
    UiRun,
}

impl Action {
    /// Every action, in the matrix's row order.
    pub const ALL: [Action; 45] = [
        Action::AgentsStart,
        Action::AgentsModel,
        Action::AgentsControl,
        Action::GraphChange,
        Action::TaskDone,
        Action::Spend,
        Action::SpendOver,
        Action::CodeRead,
        Action::CodeEdit,
        Action::CommandRun,
        Action::Commit,
        Action::MergeIntegration,
        Action::PushCi,
        Action::PushMain,
        Action::CodeCiConfig,
        Action::Machines,
        Action::JobContainer,
        Action::JobKeys,
        Action::JobMove,
        Action::JobForce,
        Action::JobSendMode,
        Action::JobUrgent,
        Action::RunnerSwitch,
        Action::RunnerBench,
        Action::Network,
        Action::Browser,
        Action::BrowserWeb,
        Action::BrowserPrivate,
        Action::Unsandboxed,
        Action::SettingsChange,
        Action::UserPrivate,
        Action::ChatProjectRead,
        Action::PluginAbilities,
        Action::ChatProjectEdit,
        Action::Huddles,
        Action::DebugRead,
        Action::DebugProbe,
        Action::DebugFork,
        Action::DebugLiveEval,
        Action::DebugDrive,
        Action::DebugRun,
        Action::StreamAccept,
        Action::AcceptLevelChange,
        Action::UiRead,
        Action::UiRun,
    ];

    /// The action's id, as the wire and the `agents-matrix` setting spell it.
    pub fn id(self) -> &'static str {
        match self {
            Action::AgentsStart => "agents.start",
            Action::AgentsModel => "agents.model",
            Action::AgentsControl => "agents.control",
            Action::GraphChange => "graph.change",
            Action::TaskDone => "task.done",
            Action::Spend => "spend",
            Action::SpendOver => "spend.over",
            Action::CodeRead => "code.read",
            Action::CodeEdit => "code.edit",
            Action::CommandRun => "command.run",
            Action::Commit => "commit",
            Action::MergeIntegration => "merge.integration",
            Action::PushCi => "push.ci",
            Action::PushMain => "push.main",
            Action::CodeCiConfig => "code.ci-config",
            Action::Machines => "machines",
            Action::JobContainer => "job.container",
            Action::JobKeys => "job.keys",
            Action::JobMove => "job.move",
            Action::JobForce => "job.force",
            Action::JobSendMode => "job.send-mode",
            Action::JobUrgent => "job.urgent",
            Action::RunnerSwitch => "runner.switch",
            Action::RunnerBench => "runner.bench",
            Action::Network => "network",
            Action::Browser => "browser",
            Action::BrowserWeb => "browser.web",
            Action::BrowserPrivate => "browser.private",
            Action::Unsandboxed => "unsandboxed",
            Action::SettingsChange => "settings.change",
            Action::UserPrivate => "user.private",
            Action::ChatProjectRead => "chat.project-read",
            Action::PluginAbilities => "plugin.abilities",
            Action::ChatProjectEdit => "chat.project-edit",
            Action::Huddles => "huddles",
            Action::DebugRead => "debug.read",
            Action::DebugProbe => "debug.probe",
            Action::DebugFork => "debug.fork",
            Action::DebugLiveEval => "debug.live-eval",
            Action::DebugDrive => "debug.drive",
            Action::DebugRun => "debug.run",
            Action::StreamAccept => "stream.accept",
            Action::AcceptLevelChange => "accept-level.change",
            Action::UiRead => "ui.read",
            Action::UiRun => "ui.run",
        }
    }

    /// The action whose id is ID.
    pub fn from_id(id: &str) -> Option<Action> {
        Action::ALL.into_iter().find(|a| a.id() == id)
    }
}

/// A cell's verdict, ordered `Allow < Ask < Never`: combining columns takes the greatest.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize, Serialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Allow,
    Ask,
    Never,
}

/// What a limit counts.  Limits compare only in the same unit.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize, Serialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum Unit {
    /// A number of things (agents started, jobs).
    Count,
    /// US dollars the gateway measured (exact).
    Usd,
    /// US dollars at API prices from reported usage (an estimate).
    UsdEst,
    Tokens,
    /// A share of a subscription's limit window, 0 to 1 (an estimate).
    LimitShare,
}

/// An amount in a unit.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Limit {
    pub amount: f64,
    pub unit: Unit,
}

/// A matrix cell: a verdict, with an optional limit (an amount over it is decided by `spend.over`).
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Cell {
    pub verdict: Verdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<Limit>,
}

/// A session's role: what its matrix column is.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize, Serialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Manager,
    Worker,
    Chat,
}

/// A matrix column: a role, a named agent (profile) or a provider.  The most restrictive of every matching column
/// wins; specificity never widens.
#[derive(
    Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize, Serialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Column {
    Role(Role),
    Agent(Bounded<String, 128>),
    Provider(Bounded<String, 64>),
}

/// The three shipped presets.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize, Serialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Preset {
    Cautious,
    Balanced,
    Autonomous,
}

/// When a time preset applies: while the user is away, or between two minutes of the day (`[from, to)`, local time;
/// `from > to` wraps past midnight).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum When {
    Away,
    Between(u16, u16),
}

/// A preset that replaces the base one at some times.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TimePreset {
    pub when: When,
    pub preset: Preset,
}

/// One cell of a layer: ACTION in COLUMN.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CellRow {
    pub action: Action,
    pub column: Column,
    pub verdict: Verdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<Limit>,
}

/// Who acts: the columns that match it.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WhoParam {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<Role>,
    /// The agent profile's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<Bounded<String, 128>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<Bounded<String, 64>>,
}

/// Facts the hub derived for a card (never an agent's text).
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Facts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<Text>,
    #[serde(default)]
    pub paths: Bounded<Vec<AbsPath>, 64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_hash: Option<Hex64>,
    /// `browser.web`: the first `host:port` the session's browser was refused (the web proxy's, never the agent's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<Text>,
    /// `browser.private`: the one target the web proxy refused, in the grant's wire form (`{"host_port": "H:P"}`, the
    /// name or the literal as asked), which a grant for exactly that target matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<serde_json::Value>,
    /// `browser.private`: the address the target resolved to and was pinned to (`ADDR:PORT`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub addr: Option<Text>,
    /// `browser.private`: that address's class, as the web policy names it (`lan`, `ula`, `link_local`, `cgnat`,
    /// `loopback`, `host_own`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<Text>,
    /// `browser.private` asked for a networked container job: the job's id (the hub's, never an agent's words); its
    /// target is then a port of the user's computer (`{"host_port": "host.drgnx.internal:PORT"}`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<Text>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct GetParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ParsedId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<ParsedId>,
    /// With WHO, the answer has the effective verdict of every action for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub who: Option<WhoParam>,
}

/// One action's effective cell for a caller.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EffectiveRow {
    pub action: Action,
    pub verdict: Verdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<Limit>,
}

/// The matrix as it stands: the base preset, the one in force now, the layers' cells, and (asked with `who`) the
/// effective verdicts.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct MatrixView {
    pub preset: Preset,
    /// The preset in force now (a time preset may replace the base).
    pub active: Preset,
    pub away: bool,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub time_presets: Vec<TimePreset>,
    /// The preset's cells with the user's, the project's and the plan's overrides applied.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub cells: Vec<CellRow>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub effective: Vec<EffectiveRow>,
    /// What an outside agent (one the user bound) can never be given, whatever a layer says.
    #[serde(default)]
    pub outside: OutsideCaps,
}

/// The caps on outside agents, read from the constants the gate itself uses (no layer, column or override changes
/// them).
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct OutsideCaps {
    /// The actions an outside agent never gets.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub never: Vec<Action>,
    /// The actions that are at most Ask for an outside agent on a record it did not create (an Allow reads as Ask).
    #[serde(default, deserialize_with = "null_as_empty")]
    pub ask_at_most: Vec<Action>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct CheckParams {
    pub action: Action,
    pub who: WhoParam,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ParsedId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<ParsedId>,
    /// The amount the action would spend or start, in the cell's unit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount: Option<f64>,
}

/// What the matrix decides, and why when it is not Allow (no card is made by a check).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckAnswer {
    pub verdict: Verdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct PresenceParams {
    pub away: bool,
}

fn check_check(p: &CheckParams) -> Result<(), Error> {
    match p.amount {
        Some(a) if !(a.is_finite() && a >= 0.0) => {
            Err(invalid("amount", "an amount: a finite number, 0 or more"))
        }
        _ => Ok(()),
    }
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "matrix/get", MatrixGet(GetParams) -> MatrixView,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the permissions matrix: the preset, the one in force, the layers' cells, and the effective verdicts for who",
        ),
        method!(
            "matrix/check", MatrixCheck(CheckParams) -> CheckAnswer,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "what the matrix decides for who doing action (no card is made)",
            check: check_check,
        ),
        method!(
            "presence/set", PresenceSet(PresenceParams) -> bool,
            size: Small,
            classes: [User], writes: false, program: Never,
            doc: "the editor says the user is away or back (never an agent): the time presets follow from the next action",
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_ids_are_the_wire_names() {
        for a in Action::ALL {
            assert_eq!(serde_json::to_value(a).unwrap(), a.id());
            assert_eq!(Action::from_id(a.id()), Some(a));
        }
        assert!(Verdict::Never > Verdict::Ask && Verdict::Ask > Verdict::Allow);
        assert_eq!(
            serde_json::to_value(Unit::LimitShare).unwrap(),
            "limit-share"
        );
        assert_eq!(
            serde_json::to_value(Column::Role(Role::Manager)).unwrap(),
            serde_json::json!({"role": "manager"})
        );
    }
}
