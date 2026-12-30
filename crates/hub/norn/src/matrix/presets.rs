//! The three shipped presets.  Balanced is the design mockup's table (`permissions-matrix`); Cautious asks where
//! Balanced allows work that reaches beyond the worktree; Autonomous allows most of what Balanced asks of the manager
//! (a done task, the CI configuration, a larger spend and fleet), but still asks for pushes to main and settings,
//! asks the worker for the CI configuration, and keeps `spend.over` Ask for the manager and chat.
//! `unsandboxed`, `user.private` and `accept-level.change` are Never in every column of every preset;
//! `stream.accept` is Ask for a manager and Never for a worker and a chat.  The browser rows: `browser` asks in
//! Cautious, is allowed in Balanced for managers and workers (asked of chat) and everywhere in Autonomous;
//! `browser.web` is allowed only in Autonomous; `browser.private` asks in every preset (and no layer can allow it).

use super::{Action, Cell, Column, Limit, Matrix, Preset, Role, Unit, Verdict};

const fn v(verdict: Verdict) -> Cell {
    Cell {
        verdict,
        limit: None,
    }
}
const ALLOW: Cell = v(Verdict::Allow);
const ASK: Cell = v(Verdict::Ask);
const NEVER: Cell = v(Verdict::Never);

const fn allow_to(amount: f64, unit: Unit) -> Cell {
    Cell {
        verdict: Verdict::Allow,
        limit: Some(Limit { amount, unit }),
    }
}

/// ACTION's cells in the manager, worker and chat columns under P.
fn row(a: Action, p: Preset) -> [Cell; 3] {
    use Action::*;
    use Preset::*;
    match (a, p) {
        (AgentsStart, Cautious) => [ASK, NEVER, NEVER],
        (AgentsStart, Balanced) => [allow_to(4.0, Unit::Count), NEVER, NEVER],
        (AgentsStart, Autonomous) => [allow_to(8.0, Unit::Count), NEVER, NEVER],
        (AgentsModel, Cautious) => [ASK, NEVER, NEVER],
        (AgentsModel, _) => [ALLOW, NEVER, NEVER],
        (AgentsControl, _) => [ALLOW, NEVER, NEVER],
        (GraphChange, _) => [ALLOW, ALLOW, NEVER],
        (TaskDone, Autonomous) => [ALLOW, NEVER, NEVER],
        (TaskDone, _) => [ASK, NEVER, NEVER],
        (Spend, Cautious) => [ASK, ASK, allow_to(1.0, Unit::Usd)],
        (Spend, Balanced) => [
            allow_to(40.0, Unit::Usd),
            allow_to(10.0, Unit::Usd),
            allow_to(2.0, Unit::Usd),
        ],
        (Spend, Autonomous) => [
            allow_to(150.0, Unit::Usd),
            allow_to(30.0, Unit::Usd),
            allow_to(5.0, Unit::Usd),
        ],
        (SpendOver, Cautious) => [NEVER, NEVER, NEVER],
        (SpendOver, _) => [ASK, NEVER, ASK],
        (CodeRead, _) => [ALLOW, ALLOW, ASK],
        (CodeEdit, _) | (Commit, _) => [ALLOW, ALLOW, NEVER],
        // a chat asks before it runs a command; a manager's and a worker's cell follows `code.edit` (`effective`)
        (CommandRun, _) => [ALLOW, ALLOW, ASK],
        (MergeIntegration, Cautious) => [ASK, NEVER, NEVER],
        (MergeIntegration, _) => [ALLOW, NEVER, NEVER],
        (PushCi, Cautious) => [ASK, NEVER, NEVER],
        (PushCi, _) => [ALLOW, NEVER, NEVER],
        (PushMain, Cautious) => [NEVER, NEVER, NEVER],
        (PushMain, _) => [ASK, NEVER, NEVER],
        (CodeCiConfig, Cautious) => [NEVER, NEVER, NEVER],
        (CodeCiConfig, Balanced) => [ASK, ASK, NEVER],
        (CodeCiConfig, Autonomous) => [ALLOW, ASK, NEVER],
        (Machines, Cautious) => [ASK, ASK, NEVER],
        (Machines, _) => [ALLOW, ALLOW, NEVER],
        (JobContainer, Cautious) => [ASK, ASK, NEVER],
        (JobContainer, _) => [ALLOW, ALLOW, NEVER],
        (JobKeys, Autonomous) => [ALLOW, ALLOW, NEVER],
        (JobKeys, _) => [ASK, ASK, NEVER],
        // the manual controls of a job (batch 10): an agent's session may place a queued job, start it past a soft hold
        // and set a project's send mode, as the user may; the record and the log name who did it. The user's `agents.matrix`
        // setting blocks a row like any other.
        (JobMove | JobForce | JobSendMode, Cautious) => [ASK, ASK, NEVER],
        (JobMove | JobForce | JobSendMode, _) => [ALLOW, ALLOW, NEVER],
        // `urgent` priority was the manager's alone (decision D4); the rows below keep today's behaviour until the user
        // changes the setting
        (JobUrgent, Cautious) => [NEVER, NEVER, NEVER],
        (JobUrgent, _) => [ALLOW, NEVER, NEVER],
        // this machine's switches and a runner's bench were the user's alone: Never for every agent column
        (RunnerSwitch | RunnerBench, _) => [NEVER, NEVER, NEVER],
        (Network, Cautious) => [ASK, ASK, ALLOW],
        (Network, _) => [ALLOW, ALLOW, ALLOW],
        (Browser, Cautious) => [ASK, ASK, ASK],
        (Browser, Balanced) => [ALLOW, ALLOW, ASK],
        (Browser, Autonomous) => [ALLOW, ALLOW, ALLOW],
        (BrowserWeb, Autonomous) => [ALLOW, ALLOW, ALLOW],
        (BrowserWeb, _) | (BrowserPrivate, _) => [ASK, ASK, ASK],
        (Unsandboxed, _) | (UserPrivate, _) => [NEVER, NEVER, NEVER],
        (SettingsChange, _) => [ASK, ASK, ASK],
        (ChatProjectRead, _) => [NEVER, NEVER, ASK],
        (PluginAbilities, Cautious) => [ASK, ASK, ASK],
        (PluginAbilities, _) => [ALLOW, ALLOW, ASK],
        // a chat edits your checkout through the pair door: ask = the Pair toggle is allowed, allow = paired from
        // the start; the chat's code.edit stays never
        (ChatProjectEdit, Cautious) => [NEVER, NEVER, NEVER],
        (ChatProjectEdit, Balanced) => [NEVER, NEVER, ASK],
        (ChatProjectEdit, Autonomous) => [NEVER, NEVER, ALLOW],
        // two agents state their positions in a huddle for the user to decide: a card first under Cautious
        (Huddles, Cautious) => [ASK, ASK, ASK],
        (Huddles, _) => [ALLOW, ALLOW, ALLOW],
        // the debugger (graphical debugging spec §19.5): everything asks under Cautious except the user's live
        // process, which it never touches; a chat asks before its probes under Balanced; a live evaluate always asks
        (DebugRead | DebugProbe | DebugFork, Cautious) => [ASK, ASK, ASK],
        (DebugRead | DebugFork, _) => [ALLOW, ALLOW, ALLOW],
        (DebugProbe, Balanced) => [ALLOW, ALLOW, ASK],
        (DebugProbe, Autonomous) => [ALLOW, ALLOW, ALLOW],
        (DebugLiveEval | DebugDrive, Cautious) => [NEVER, NEVER, NEVER],
        (DebugLiveEval, _) | (DebugDrive, Balanced) => [ASK, ASK, ASK],
        (DebugDrive, Autonomous) => [ALLOW, ALLOW, ALLOW],
        // a session in a job of its own on a runner: a card, but for a manager and a worker under Autonomous
        (DebugRun, Autonomous) => [ALLOW, ALLOW, ASK],
        (DebugRun, _) => [ASK, ASK, ASK],
        // acceptance (editing-model spec §4.3): a manager asks before a stream's events go onto a real branch, a
        // worker and a chat never accept; a level is the user's alone, so no column has it (`always_never`)
        (StreamAccept, _) => [ASK, NEVER, NEVER],
        (AcceptLevelChange, _) => [NEVER, NEVER, NEVER],
        // the UI's agent API (living-document UI spec §11): reading the editor's panes as the user sees them asks under
        // Cautious and is allowed otherwise (a chat asks under Balanced, as `code.read` does); running a command of an
        // object is a user's act: never under Cautious, asked under Balanced, allowed to a manager and a worker under
        // Autonomous; a chat never runs one
        (UiRead, Cautious) => [ASK, ASK, ASK],
        (UiRead, Balanced) => [ALLOW, ALLOW, ASK],
        (UiRead, Autonomous) => [ALLOW, ALLOW, ALLOW],
        (UiRun, Cautious) => [NEVER, NEVER, NEVER],
        (UiRun, Balanced) => [ASK, ASK, NEVER],
        (UiRun, Autonomous) => [ALLOW, ALLOW, NEVER],
    }
}

/// The matrix of preset P: every action in the three role columns.
pub fn preset(p: Preset) -> Matrix {
    let mut m = Matrix::default();
    for a in Action::ALL {
        let cells = row(a, p);
        for (role, cell) in [Role::Manager, Role::Worker, Role::Chat]
            .into_iter()
            .zip(cells)
        {
            m.set(a, Column::Role(role), cell);
        }
    }
    m
}
