//! What the list of agents says of an agent: its state, its words, its dot, its place in the list and what the user can do
//! with it (docs/develop/agents-panel.md). Pure: each function reads the hub's row and nothing else, and no view makes a
//! state or a word of its own. A match here has no arm for "the others": a new state of the hub does not compile until it
//! has its words.

use mynd::Dot;
use runstav::methods::agent_rows::{
    AgentRow, AnsweredBy, AnsweredWhat, RowClosed, RowEnded, RowFail, RowHold, RowLife, RowLimit,
    RowMoves, RowNow, RowPauser, RowRequest, RowSwap, RowWhere,
};
use runstav::methods::matrix::Unit;

/// The state that a row shows. Of several that are true the first one shows: the life, then a question, then the holds in
/// the hub's order, then the turn.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum RowState {
    Starting,
    Changes(RowSwap),
    StartsAgain {
        attempt: u32,
        of: u32,
    },
    /// A question waits; its title.
    NeedsYou {
        first: String,
    },
    /// A turn runs. STOPS: it stops after its step.
    Works {
        doing: Option<String>,
        stops: bool,
    },
    /// It waits for these jobs (none: the hub does not say which).
    WaitsFor {
        jobs: Vec<String>,
    },
    Budget,
    YouTookOver,
    StoppedByYou,
    PausedBy(RowPauser),
    Moves(RowMoves),
    PromptFailed(RowFail),
    Ready {
        files: u32,
    },
    /// Another program's: what it does as its program says, and the words of its row.
    Outside {
        now: RowNow,
        words: String,
    },
    ProgramEnded,
    DidNotStart {
        why: String,
    },
    Closed(RowClosed),
    Ended(RowEnded),
}

/// The state of ROW.
pub(crate) fn row_state(row: &AgentRow) -> RowState {
    match &row.life {
        RowLife::Outside { at, now } => RowState::Outside {
            now: *now,
            words: outside_words(row, *at, *now),
        },
        RowLife::Ended { reason } => RowState::Ended(reason.clone()),
        RowLife::ProgramEnded { .. } => RowState::ProgramEnded,
        RowLife::DidNotStart { why } => RowState::DidNotStart { why: why.clone() },
        RowLife::Changes { swap } => RowState::Changes(*swap),
        RowLife::StartsAgain { attempt, of } => RowState::StartsAgain {
            attempt: *attempt,
            of: *of,
        },
        RowLife::Starting => RowState::Starting,
        // it rests with no program, and only the user can end that: the row says what they have to do
        RowLife::Closed { why } if !row.needs_you => RowState::Closed(*why),
        RowLife::Closed { .. } | RowLife::Live => live_state(row),
    }
}

fn live_state(row: &AgentRow) -> RowState {
    if let Some(first) = row.requests.first() {
        return RowState::NeedsYou {
            first: plain(&first.title),
        };
    }
    let works = |stops: bool| RowState::Works {
        doing: row
            .doing
            .as_deref()
            .map(|d| plain(&d.replace('`', "")))
            .filter(|d| !d.is_empty()),
        stops,
    };
    if let Some(hold) = row.holds.first() {
        if row.working && pauses(hold) {
            return works(true);
        }
        return match hold {
            RowHold::TookOver { .. } => RowState::YouTookOver,
            RowHold::Budget { .. } => RowState::Budget,
            RowHold::Failed { kind } => RowState::PromptFailed(*kind),
            RowHold::Stopped { .. } => RowState::StoppedByYou,
            RowHold::Paused { by, .. } => RowState::PausedBy(*by),
            RowHold::Moves { why, .. } => RowState::Moves(*why),
            RowHold::WaitsForJob { .. } => RowState::WaitsFor { jobs: jobs(row) },
        };
    }
    if row.working {
        return works(false);
    }
    let jobs = jobs(row);
    if jobs.is_empty() {
        RowState::Ready { files: row.files }
    } else {
        RowState::WaitsFor { jobs }
    }
}

/// Whether HOLD lets the step that runs end first.
fn pauses(hold: &RowHold) -> bool {
    match hold {
        RowHold::TookOver { pausing }
        | RowHold::Budget { pausing, .. }
        | RowHold::Stopped { pausing }
        | RowHold::Paused { pausing, .. }
        | RowHold::Moves { pausing, .. }
        | RowHold::WaitsForJob { pausing } => *pausing,
        RowHold::Failed { .. } => false,
    }
}

fn jobs(row: &AgentRow) -> Vec<String> {
    let of = row.waiting_on.as_deref().unwrap_or_default();
    of.split(',')
        .map(str::trim)
        .filter(|j| !j.is_empty())
        .map(str::to_owned)
        .collect()
}

/// WORDS of an agent on one line, with no marks of code around the whole of them.
pub(crate) fn plain(words: &str) -> String {
    let line = words.trim();
    let code = line.strip_prefix('`').and_then(|l| l.strip_suffix('`'));
    let line = code.filter(|l| !l.contains('`')).unwrap_or(line);
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn files(n: u32) -> String {
    match n {
        1 => "1 file".to_owned(),
        n => format!("{n} files"),
    }
}

/// STATE in words. MANAGER is the name of the agent that manages this one, when the list has it.
pub(crate) fn sentence(state: &RowState, manager: Option<&str>) -> String {
    match state {
        RowState::Starting => "Starting\u{2026}".to_owned(),
        RowState::Changes(RowSwap::Rewind) => "Goes back\u{2026}".to_owned(),
        RowState::Changes(RowSwap::Rotate) => "Starts a new conversation\u{2026}".to_owned(),
        RowState::Changes(RowSwap::Move) => "Moves to another agent\u{2026}".to_owned(),
        RowState::StartsAgain { attempt, of } => format!("Starts again, try {attempt} of {of}"),
        RowState::NeedsYou { first } if first.is_empty() => "Asks for your answer".to_owned(),
        RowState::NeedsYou { first } => format!("Asks: {first}"),
        RowState::Works { doing, stops } => {
            let doing = doing.clone().unwrap_or_else(|| "Working".to_owned());
            if *stops {
                format!("{doing}, stops after this step")
            } else {
                doing
            }
        }
        RowState::WaitsFor { jobs } => match jobs.as_slice() {
            [] => "Waits for a job".to_owned(),
            [one] => format!("Waits for the job \u{201c}{one}\u{201d}"),
            more => format!("Waits for {} jobs", more.len()),
        },
        RowState::Budget => "Waits: the budget is used up".to_owned(),
        RowState::YouTookOver => "Waits: you took over".to_owned(),
        RowState::StoppedByYou => "Stopped by you".to_owned(),
        RowState::PausedBy(RowPauser::Manager) => match manager {
            Some(name) => format!("Paused by its manager, {name}"),
            None => "Paused by its manager".to_owned(),
        },
        RowState::PausedBy(RowPauser::Supervisor) => "Paused by drgnx's supervisor".to_owned(),
        RowState::Moves(RowMoves::Move) => "Waits: drgnx moves it".to_owned(),
        RowState::Moves(RowMoves::Revert) => "Waits: drgnx puts files back".to_owned(),
        RowState::PromptFailed(RowFail::NotSent) => "Failed: the message was not sent".to_owned(),
        RowState::PromptFailed(RowFail::Cut) => "Failed: the message was cut".to_owned(),
        RowState::PromptFailed(RowFail::Refused) => {
            "Failed: the agent did not take the message".to_owned()
        }
        RowState::Ready { files: 0 } => "Ready".to_owned(),
        RowState::Ready { files: n } => format!("Done: {} changed", files(*n)),
        RowState::Outside { words, .. } => words.clone(),
        RowState::ProgramEnded => "Its program ended".to_owned(),
        RowState::DidNotStart { why } => {
            let why = plain(why);
            if why.is_empty() {
                "Failed: it did not start".to_owned()
            } else {
                format!("Failed: {why}")
            }
        }
        RowState::Closed(RowClosed::IdleOnJob) => "Rests".to_owned(),
        RowState::Closed(RowClosed::Detached) => {
            "Rests: the new conversation did not come".to_owned()
        }
        RowState::Ended(why) => ended(why),
    }
}

/// The words of a row of another program: where it runs or waits, else what it is about.
fn outside_words(row: &AgentRow, at: RowWhere, now: RowNow) -> String {
    match (at, now, &row.program, &row.title) {
        (RowWhere::Background, _, Some(program), _) => {
            format!("In the background of {}", program.name)
        }
        (_, RowNow::Waits, ..) => "Waits for you in its terminal".to_owned(),
        (.., Some(title)) => title.clone(),
        _ => "In a terminal".to_owned(),
    }
}

fn ended(why: &RowEnded) -> String {
    match why {
        RowEnded::UserStop | RowEnded::UserKill => "You ended it".to_owned(),
        RowEnded::LockBroken { .. } => "Its sandbox broke".to_owned(),
        RowEnded::AgentExit { code: 0 } => "Its program ended".to_owned(),
        RowEnded::AgentExit { code } => format!("Its program ended with code {code}"),
        RowEnded::ResumeFailed { tries: 1, .. } => "Did not start after 1 try".to_owned(),
        RowEnded::ResumeFailed { tries, .. } => format!("Did not start after {tries} tries"),
        RowEnded::ProfileGone { .. } => "Its profile is gone".to_owned(),
        RowEnded::Unreadable { .. } => "Its saved state cannot be read".to_owned(),
    }
}

/// The dot of a row in STATE: orange needs the user, blue runs, grey starts or waits, the ring is stopped, ended or
/// unknown, green is done and red failed.
pub(crate) fn dot(state: &RowState) -> Dot {
    match state {
        RowState::NeedsYou { .. } | RowState::Budget => Dot::NeedsYou,
        RowState::Works { .. } => Dot::Runs,
        RowState::Starting
        | RowState::Changes(_)
        | RowState::StartsAgain { .. }
        | RowState::WaitsFor { .. }
        | RowState::Moves(_)
        | RowState::Closed(_) => Dot::Waits,
        RowState::YouTookOver | RowState::StoppedByYou | RowState::PausedBy(_) => Dot::Off,
        RowState::Outside { now, .. } => match now {
            RowNow::Works => Dot::Runs,
            RowNow::Waits => Dot::Waits,
            RowNow::Ready | RowNow::Unknown => Dot::Off,
        },
        RowState::Ready { .. } => Dot::Done,
        RowState::PromptFailed(_) | RowState::ProgramEnded | RowState::DidNotStart { .. } => {
            Dot::Failed
        }
        RowState::Ended(why) => match why {
            RowEnded::UserStop | RowEnded::UserKill | RowEnded::AgentExit { code: 0 } => Dot::Off,
            RowEnded::AgentExit { .. }
            | RowEnded::LockBroken { .. }
            | RowEnded::ResumeFailed { .. }
            | RowEnded::ProfileGone { .. }
            | RowEnded::Unreadable { .. } => Dot::Failed,
        },
    }
}

/// The groups of the list, in their order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Group {
    NeedYou,
    Running,
    Waiting,
    Done,
    Stopped,
    Failed,
    Ended,
}

impl Group {
    /// The place of a group here is its number in what is kept of the panel: a new one comes last.
    pub(crate) const ALL: [Group; 7] = [
        Group::NeedYou,
        Group::Running,
        Group::Waiting,
        Group::Done,
        Group::Stopped,
        Group::Failed,
        Group::Ended,
    ];

    pub(crate) fn number(self) -> u8 {
        self as u8
    }

    pub(crate) fn of(number: u8) -> Option<Group> {
        Group::ALL.get(usize::from(number)).copied()
    }

    /// The words of its heading over N rows.
    pub(crate) fn heading(self, n: usize) -> String {
        let name = match self {
            Group::NeedYou => "Need you",
            Group::Running => "Running",
            Group::Waiting => "Waiting",
            Group::Done => "Done",
            Group::Stopped => "Stopped",
            Group::Failed => "Failed",
            Group::Ended => "Ended",
        };
        format!("{name} \u{b7} {n}")
    }
}

/// The group of ROW, which is in STATE. That it needs the user is the hub's word, never worked out here.
pub(crate) fn group(row: &AgentRow, state: &RowState) -> Group {
    if row.needs_you {
        return Group::NeedYou;
    }
    match state {
        RowState::NeedsYou { .. } | RowState::Budget => Group::NeedYou,
        RowState::Starting
        | RowState::Changes(_)
        | RowState::StartsAgain { .. }
        | RowState::Works { .. } => Group::Running,
        RowState::WaitsFor { .. }
        | RowState::YouTookOver
        | RowState::Moves(_)
        | RowState::Outside { .. }
        | RowState::Closed(_) => Group::Waiting,
        RowState::Ready { .. } => Group::Done,
        RowState::StoppedByYou | RowState::PausedBy(_) => Group::Stopped,
        RowState::PromptFailed(_) | RowState::ProgramEnded | RowState::DidNotStart { .. } => {
            Group::Failed
        }
        RowState::Ended(_) => Group::Ended,
    }
}

/// A row with what the list reads of it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Line {
    pub row: AgentRow,
    pub state: RowState,
    pub group: Group,
}

/// ROWS in the order of the list: by group, in a group the newest change of state first.
pub(crate) fn in_order<'a>(rows: impl IntoIterator<Item = &'a AgentRow>) -> Vec<Line> {
    let mut lines: Vec<Line> = rows
        .into_iter()
        .map(|row| {
            let state = row_state(row);
            Line {
                group: group(row, &state),
                state,
                row: row.clone(),
            }
        })
        .collect();
    lines.sort_by(|a, b| {
        let newest = b.row.since.total_cmp(&a.row.since);
        let one_name = || (&a.row.name, &a.row.id).cmp(&(&b.row.name, &b.row.id));
        a.group.cmp(&b.group).then(newest).then_with(one_name)
    });
    lines
}

/// What stands beside the title of the panel: at most two counts, and that agents need the user is always one of them.
/// In a NARROW panel it is the only one.
pub(crate) fn counts(lines: &[Line], narrow: bool) -> String {
    let of = |f: &dyn Fn(&Line) -> bool| lines.iter().filter(|l| f(l)).count();
    let one = |n: usize, one: &str, many: &str| {
        (n > 0).then(|| format!("{n} {}", if n == 1 { one } else { many }))
    };
    let need = one(of(&|l| l.group == Group::NeedYou), "needs you", "need you");
    let starts = |l: &Line| {
        matches!(
            l.state,
            RowState::Starting | RowState::Changes(_) | RowState::StartsAgain { .. }
        )
    };
    let mut parts: Vec<String> = [
        one(
            of(&|l| l.group == Group::Running && !starts(l)),
            "running",
            "running",
        ),
        one(
            of(&|l| l.group == Group::Running && starts(l)),
            "starts",
            "start",
        ),
        one(of(&|l| l.group == Group::Failed), "failed", "failed"),
        one(
            of(&|l| l.group == Group::Waiting && !l.row.is_outside()),
            "waits",
            "wait",
        ),
    ]
    .into_iter()
    .flatten()
    .collect();
    if narrow && need.is_some() {
        parts.clear();
    }
    parts.truncate(if need.is_some() { 1 } else { 2 });
    parts.extend(need);
    parts.join(" \u{b7} ")
}

/// A moment before this one (September 2001) is not a time that an agent can have: it is not known.
const KNOWN: f64 = 1.0e9;

/// How long ago SINCE was at NOW (seconds since the epoch), in the few letters of a row; empty when it is not known.
pub(crate) fn ago(since: f64, now: f64) -> String {
    if since < KNOWN {
        return String::new();
    }
    let minutes = ((now - since).max(0.0) / 60.0) as u64;
    match minutes {
        0 => "now".to_owned(),
        1..60 => format!("{minutes}m"),
        60..1440 => format!("{}h", minutes / 60),
        1440..10_080 => {
            // day 0 of the epoch is a Thursday
            const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
            let day = stund::local(since as u64).day;
            DAYS[day.rem_euclid(7) as usize].to_owned()
        }
        _ => format!("{}d", minutes / 1440),
    }
}

/// The clock time of AT (seconds since the epoch): what a row shows while the hub is away, as nothing goes on then that
/// the editor knows of.
pub(crate) fn clock(at: f64) -> String {
    if at < KNOWN {
        return String::new();
    }
    let minute = stund::local(at as u64).minute;
    format!("{:02}:{:02}", minute / 60, minute % 60)
}

/// The seconds from NOW until the words of a row of SINCE change; none when they change on no minute that is near.
pub(crate) fn next_words(since: f64, now: f64) -> Option<f64> {
    if since < KNOWN {
        return None;
    }
    let age = (now - since).max(0.0);
    let step = if age < 3600.0 { 60.0 } else { 3600.0 };
    Some(step - age % step)
}

/// What the user can do with an agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Act {
    Read,
    Stop,
    TakeOver,
    GiveBack,
    StartAgain,
    Undo,
    End,
    Remove,
}

impl Act {
    /// Its command, and its words in the menu.
    pub(crate) fn command(self) -> (&'static str, &'static str) {
        match self {
            Act::Read => ("agent.open", "Read the conversation"),
            Act::Stop => ("agent.stop", "Stop"),
            Act::TakeOver => ("agent.take-over", "Take over"),
            Act::GiveBack => ("agent.give-back", "Give it back"),
            Act::StartAgain => ("agent.resume", "Start again"),
            Act::Undo => ("review.undo-all", "Undo its work\u{2026}"),
            Act::End => ("agent.end", "End\u{2026}"),
            Act::Remove => ("agent.forget", "Remove from the list"),
        }
    }
}

/// What the menu of ROW in STATE has.
pub(crate) fn acts(row: &AgentRow, state: &RowState) -> Vec<Act> {
    // the agent takes no second hand on the wheel
    let take = !row
        .holds
        .iter()
        .any(|h| matches!(h, RowHold::TookOver { .. }));
    match state {
        RowState::Outside { .. } | RowState::Moves(_) => Vec::new(),
        RowState::Starting => vec![Act::Stop],
        RowState::Changes(_) | RowState::StartsAgain { .. } => vec![Act::End],
        RowState::NeedsYou { .. } | RowState::Works { .. } if take => {
            vec![Act::Stop, Act::TakeOver, Act::End]
        }
        RowState::NeedsYou { .. } | RowState::Works { .. } => vec![Act::Stop, Act::End],
        RowState::WaitsFor { .. } if row.working => vec![Act::Stop, Act::End],
        RowState::YouTookOver => vec![Act::GiveBack, Act::End],
        RowState::WaitsFor { .. }
        | RowState::Budget
        | RowState::StoppedByYou
        | RowState::PausedBy(_)
        | RowState::PromptFailed(_)
        | RowState::Ready { .. } => vec![Act::End],
        RowState::ProgramEnded | RowState::DidNotStart { .. } | RowState::Closed(_) => {
            vec![Act::StartAgain, Act::End]
        }
        // the hub starts an ended session again with its conversation
        RowState::Ended(_) => vec![Act::StartAgain, Act::Remove],
    }
}

/// [`acts`] as the menu has them. An agent that ended has no field that leads to its conversation: the menu does, when the
/// conversation is not open there already (READS). One that changed files has the undo of all of it, before the end.
pub(crate) fn menu(row: &AgentRow, state: &RowState, reads: bool) -> Vec<Act> {
    let mut acts = acts(row, state);
    if matches!(state, RowState::Ended(_)) && !reads {
        acts.insert(0, Act::Read);
    }
    if row.review > 0 && !row.is_outside() {
        let last = acts
            .iter()
            .position(|a| matches!(a, Act::End | Act::Remove));
        acts.insert(last.unwrap_or(acts.len()), Act::Undo);
    }
    acts
}

/// A line below the list for a hold: its icon, whether something is wrong, its words, and its button.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Note {
    pub warns: bool,
    pub words: String,
    pub act: Option<(&'static str, &'static str)>,
}

/// The notes of ROW below the list. The hold that the row itself says has one only when it has a button; each other
/// one has its own, so none is hidden.
pub(crate) fn notes(row: &AgentRow, state: &RowState, manager: Option<&str>) -> Vec<Note> {
    if matches!(state, RowState::Ended(_) | RowState::Outside { .. }) {
        return Vec::new();
    }
    let name = &row.name;
    let mut out = Vec::new();
    for (i, hold) in row.holds.iter().enumerate() {
        let quiet = |state: RowState| Note {
            warns: false,
            words: format!("{}.", sentence(&state, manager)),
            act: None,
        };
        let (always, note) = match hold {
            RowHold::TookOver { pausing: true } => (
                true,
                Note {
                    warns: false,
                    words: format!("You take over. {name} stops after this step."),
                    act: None,
                },
            ),
            RowHold::TookOver { pausing: false } => (
                true,
                Note {
                    warns: false,
                    words: format!(
                        "You work in its folder now. When you give the work back, {name} gets your changes first."
                    ),
                    act: Some(("agent.give-back", "Give it back")),
                },
            ),
            RowHold::Budget { limits, .. } => (true, budget_note(name, limits)),
            RowHold::Failed { kind } => (false, quiet(RowState::PromptFailed(*kind))),
            RowHold::Stopped { .. } => (false, quiet(RowState::StoppedByYou)),
            RowHold::Paused { by, .. } => (false, quiet(RowState::PausedBy(*by))),
            RowHold::Moves { why, .. } => (false, quiet(RowState::Moves(*why))),
            RowHold::WaitsForJob { .. } => (false, quiet(RowState::WaitsFor { jobs: jobs(row) })),
        };
        // of a hold that lets the step end, the row says only "stops after this step"
        let said = i == 0 && !matches!(state, RowState::NeedsYou { .. } | RowState::Works { .. });
        if always || !said {
            out.push(note);
        }
    }
    out
}

fn budget_note(name: &str, limits: &[RowLimit]) -> Note {
    use runstav::methods::timeline::BudgetScope as S;
    let of = match limits.first().map(|l| &l.scope) {
        Some(S::Project(_)) => "this project",
        Some(S::Spec(_)) => "this specification",
        Some(S::Plan(_)) => "this plan",
        Some(S::Run(_)) => "this run",
        Some(S::Task(_)) => "this task",
        Some(S::Manager(_)) => "its manager",
        Some(S::Worker(_)) => "this agent",
        // the limit is of something above it that has no card of its own: there is nothing to raise from here, and no
        // other place to name
        None => {
            return Note {
                warns: true,
                words: format!("The budget is used up, and {name} waits."),
                act: None,
            };
        }
    };
    Note {
        warns: true,
        words: format!("The budget of {of} is used up. {name} goes on when you raise it."),
        act: Some(("agent.raise-budget", "Raise the budget\u{2026}")),
    }
}

/// N of UNIT, in words.
fn amount(n: f64, unit: Unit) -> String {
    match unit {
        Unit::Usd | Unit::UsdEst => format!("{n:.2} USD"),
        Unit::Tokens => format!("{} tokens", thousands(n)),
        Unit::Count => thousands(n),
        Unit::LimitShare => format!("{:.0} % of the weekly limit", n * 100.0),
    }
}

fn thousands(n: f64) -> String {
    let digits = format!("{:.0}", n.max(0.0));
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The limit that a raise of LIMIT asks for.
pub(crate) fn raised(limit: f64) -> f64 {
    limit * 2.0
}

/// The question before LIMIT is raised: what is so, and the words of the button that raises it.
pub(crate) fn raise_words(limit: &RowLimit) -> (String, String) {
    let say = |n| amount(n, limit.unit);
    (
        format!(
            "The limit is {}, and {} is used.",
            say(limit.limit),
            say(limit.spent)
        ),
        format!("Raise it to {}", say(raised(limit.limit))),
    )
}

/// The title of the card of the question ASK of the agent NAME.
pub(crate) fn ask_title(name: &str, ask: &RowRequest) -> String {
    match ask.kind.as_deref() {
        Some("execute") => format!("{name} wants to run a command"),
        Some("edit") => format!("{name} wants to change a file"),
        Some("delete") => format!("{name} wants to delete a file"),
        Some("move") => format!("{name} wants to move a file"),
        Some("read" | "search") => format!("{name} wants to read a file"),
        Some("fetch") => format!("{name} wants to read a web page"),
        // the agent's own kind of act
        Some(_) | None => format!("{name} asks for your answer"),
    }
}

/// The lines of what ASK is about: the command or the title as the agent sent it, then the files that the title does
/// not name. Each with whether it is prose: a question in words is not code.
pub(crate) fn ask_lines(ask: &RowRequest) -> Vec<(String, bool)> {
    let whole = ask.title.trim();
    let title = whole.trim_matches('`');
    let prose = ask.kind.as_deref() != Some("execute") && title == whole;
    let of = |words: &str, prose: bool| -> Vec<(String, bool)> {
        words.lines().map(|l| (l.to_owned(), prose)).collect()
    };
    let mut lines = of(title, prose);
    if let Some(detail) = ask.detail.as_deref()
        && !title.contains(detail)
    {
        lines.extend(of(detail, false));
    }
    lines.extend(ask.change.iter().map(|l| (super::words::shown(l), false)));
    lines.extend(ask.note.iter().map(|n| (n.clone(), true)));
    lines
}

/// The line of the card of ASK about the values that it does not show; empty when it shows all.
pub(crate) fn more_values(ask: &RowRequest) -> String {
    match ask.unshown.len() {
        0 => String::new(),
        1 => "1 more value".to_owned(),
        n => format!("{n} more values"),
    }
}

/// The lines of VALUES, each `name: value`: its name, on its first line alone, and the text of the line.
pub(crate) fn value_lines(values: &[String]) -> Vec<(String, String)> {
    let shown = super::words::shown;
    let mut out = Vec::new();
    for value in values {
        let (name, text) = value.split_once(": ").unwrap_or(("", value));
        let mut name = shown(name);
        for line in text.split('\n') {
            out.push((std::mem::take(&mut name), shown(line)));
        }
    }
    out
}

/// An answer that the user can give: the option's id, the words of its button, and its command.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Answer {
    pub option: String,
    pub words: String,
    pub command: &'static str,
}

/// The buttons of ASK: exactly the options that the agent sent, in the order allow once, allow always, deny, and then its
/// own ones in its own words.
pub(crate) fn answers(ask: &RowRequest) -> Vec<Answer> {
    let known = [
        ("allow_once", "Allow once", "agent.allow-once"),
        ("allow_always", "Allow in this chat", "agent.allow-chat"),
        ("reject_once", "Deny", "agent.deny"),
    ];
    let mut out = Vec::new();
    let mut taken = Vec::new();
    for (kind, words, command) in known {
        if let Some(at) = ask.options.iter().position(|o| o.kind == kind) {
            taken.push(at);
            out.push(Answer {
                option: ask.options[at].id.clone(),
                words: words.to_owned(),
                command,
            });
        }
    }
    for (at, o) in ask.options.iter().enumerate() {
        if !taken.contains(&at) {
            out.push(Answer {
                option: o.id.clone(),
                words: if o.name.trim().is_empty() {
                    o.id.clone()
                } else {
                    plain(&o.name)
                },
                command: "agent.answer",
            });
        }
    }
    out
}

/// Why the user is asked, as far as the question itself says. Empty for a question that asks for no permission: it has
/// nothing to do with a grant.
pub(crate) fn ask_reason(ask: &RowRequest) -> String {
    let permission = |o: &str| o == "allow_once" || o == "allow_always";
    match ask.options.iter().any(|o| permission(&o.kind)) {
        true => "Outside its grant.".to_owned(),
        false => String::new(),
    }
}

/// The line of a question that went, and nobody here answered it.
pub(crate) const ENDED: &str = "The question ended";

/// The line that stays when a question went: how it was answered.
pub(crate) fn outcome(by: AnsweredBy, what: AnsweredWhat) -> &'static str {
    match (what, by) {
        (AnsweredWhat::AllowedOnce, _) => "Allowed once",
        (AnsweredWhat::AllowedAlways, _) => "Allowed in this chat",
        (AnsweredWhat::Denied, AnsweredBy::You) => "Denied by you",
        (AnsweredWhat::Denied, AnsweredBy::Rules) => "Denied by the rules",
        (AnsweredWhat::Denied, AnsweredBy::Turn) | (AnsweredWhat::Ended, _) => ENDED,
    }
}

/// What the answer of the option KIND is called when it was given here.
pub(crate) fn answered(kind: &str) -> &'static str {
    match kind {
        "allow_once" => "Allowed once",
        "allow_always" => "Allowed in this chat",
        "reject_once" | "reject_always" => "Denied by you",
        // the agent's own option
        _ => "Answered by you",
    }
}

/// The row of the agent ID, live and at rest, with the fields of MORE over it: for the scenes and the tests.
pub(crate) fn made(id: &str, more: serde_json::Value) -> Result<AgentRow, serde_json::Error> {
    let mut row = serde_json::json!({
        "id": id, "name": "Claude", "sign": "C", "number": 1, "folder": "/srv/aurora",
        "life": { "state": "live" }, "holds": [], "turn": 1, "working": false, "since": 0.0,
        "files": 0, "requests": [], "queue": [], "needs_you": false,
    });
    if let (Some(row), serde_json::Value::Object(more)) = (row.as_object_mut(), more) {
        row.extend(more);
    }
    serde_json::from_value(row)
}

#[cfg(test)]
mod tests;
