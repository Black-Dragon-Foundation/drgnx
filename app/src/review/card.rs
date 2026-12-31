//! The undo card: what an undo of a step, a turn or a session would do, and how it went. Pure: the hub's answers and what the
//! user selected go in, and what [`super::page`] draws comes out.
//!
//! Nothing is undone that the card did not show. A file whose text is another one than at the opening of the card loses its
//! box's check, and stands in a group of its own until the user selects it again. A start names the text of each file by the
//! hash and the lines that the card showed.

use std::collections::{BTreeMap, BTreeSet};

use mynd::Ink;
use runstav::methods::review::{
    Card, CardFile, FileRefusal, LineRange, NoUndo, ReviewItem, RunState, StopWhy, TurnUndo,
    UndoRun,
};
use serde_json::{Value, json};

use super::feed::{Choice, Got};
use super::page::{
    Btn, Empty, End, FileHead, Foot, Heading, Kind, Page, Question, Runs, Sign, Strip, Tick, Tone,
    blank_page,
};
use super::rows::{self, Group, Item, Pick, no_name, told};
use super::text::{self, Row};
use super::{Agent, Ctx, Shown};
use crate::parts::{ENTER, plural};

/// From more files than this only what the user has to look at is open.
const MANY: usize = 100;

/// What a file was when the user saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Stamp {
    hash: Option<String>,
    parts: Vec<LineRange>,
    name: bool,
}

impl Stamp {
    fn of(f: &CardFile) -> Stamp {
        Stamp {
            hash: f.hash.clone(),
            parts: f.parts.iter().map(|p| p.now).collect(),
            name: f.name.is_some(),
        }
    }
}

/// The state of a card that is not the hub's.
#[derive(Clone, Debug)]
pub(super) struct CardView {
    pub choice: Choice,
    /// The files as they were when the card opened.
    seen: Option<BTreeMap<String, Stamp>>,
    /// What the user selected and did not select, and the text that they saw then.
    picks: BTreeMap<String, (Stamp, bool)>,
    /// How many files the card had at first.
    total: usize,
    /// The undo that the card shows.
    pub run: Option<u64>,
    /// The operations that a take-back asks about, of the undo of that number.
    pub asks: Option<(u64, Vec<u64>)>,
    /// The files that a take-back did not write.
    not_back: Vec<FileRefusal>,
}

impl CardView {
    pub fn new(choice: Choice) -> CardView {
        CardView {
            choice,
            seen: None,
            picks: BTreeMap::new(),
            total: 0,
            run: None,
            asks: None,
            not_back: Vec::new(),
        }
    }

    /// The undo was taken back, but for the files REFUSED: the card is as if it had just opened.
    pub fn starts_again(&mut self, refused: Vec<FileRefusal>) {
        *self = CardView {
            not_back: refused,
            ..CardView::new(self.choice)
        };
    }

    /// CARD is what the hub says; the first one is what the user saw at the opening.
    pub fn takes(&mut self, card: &Card) {
        if self.seen.is_none() {
            let stamps = card.files.iter().map(|f| (f.path.clone(), Stamp::of(f)));
            self.seen = Some(stamps.collect());
            self.total = card.files.len();
        }
    }

    fn changed(&self, f: &CardFile) -> bool {
        let seen = self.seen.as_ref();
        seen.is_some_and(|s| s.get(&f.path) != Some(&Stamp::of(f)))
    }

    /// Whether FILE is selected.
    fn on(&self, f: &CardFile, ctx: &Ctx, run: Option<&UndoRun>) -> bool {
        if !can(f) {
            return false;
        }
        match self.picks.get(&f.path) {
            Some((stamp, on)) if *stamp == Stamp::of(f) => *on,
            _ if self.changed(f) || ctx.unsaved(f) || rows::for_good(&f.parts) => false,
            _ => match run.and_then(|r| refused(r, &f.path)) {
                Some(why) => *why == NoUndo::OpenForWriting,
                // what the user did not select before the undo is not selected after it
                None => run.is_none() && f.selected,
            },
        }
    }

    /// The user selects the files PATHS, or, when all of them are selected, none of them.
    pub fn toggle(&mut self, paths: &[&str], card: &Card, ctx: &Ctx, run: Option<&UndoRun>) {
        let files = card.files.iter();
        let files: Vec<&CardFile> = files
            .filter(|f| can(f) && paths.contains(&f.path.as_str()))
            .collect();
        let on = !files.iter().all(|f| self.on(f, ctx, run));
        for f in files {
            self.picks.insert(f.path.clone(), (Stamp::of(f), on));
        }
    }

    /// The parameters of `undo/start` for what is selected in CARD; none when nothing is.
    pub fn start(&self, card: &Card, ctx: &Ctx, run: Option<&UndoRun>) -> Option<Value> {
        let on = |f: &&CardFile| self.on(f, ctx, run);
        let files: Vec<&CardFile> = card.files.iter().filter(on).collect();
        if files.is_empty() {
            return None;
        }
        let also: BTreeSet<u64> = files
            .iter()
            .flat_map(|f| f.parts.iter().filter(|p| p.mixed))
            .flat_map(|p| p.also.iter().copied())
            .collect();
        let items: Vec<ReviewItem> = files.into_iter().map(item).collect();
        Some(json!({
            "session": ctx.agent.session,
            "choice": self.choice.wire(),
            "files": items,
            "also": also,
        }))
    }
}

fn item(f: &CardFile) -> ReviewItem {
    ReviewItem {
        path: f.path.clone(),
        hash: f.hash.clone(),
        parts: f.parts.iter().map(|p| p.now).collect(),
        name: f.name.as_ref().map(|_| true),
    }
}

/// Whether the user can select F.
fn can(f: &CardFile) -> bool {
    f.no_undo.is_none() && (!f.parts.is_empty() || f.name.is_some())
}

fn refused<'a>(run: &'a UndoRun, path: &str) -> Option<&'a NoUndo> {
    let mut all = run.refused.iter();
    all.find(|r| r.path == path).map(|r| &r.refused)
}

fn counts(run: &UndoRun) -> (usize, usize) {
    let (RunState::Running { done, of }
    | RunState::Stopped { done, of, .. }
    | RunState::Done { done, of }) = run.run;
    (done as usize, of as usize)
}

/// The files of the card, in the order of the list.
fn items(v: &CardView, card: Option<&Card>, run: Option<&UndoRun>, ctx: &Ctx) -> Vec<Item> {
    let mut out = Vec::new();
    let mut named: BTreeSet<&str> = BTreeSet::new();
    let ended = run.is_none_or(|r| matches!(r.run, RunState::Done { .. }));
    for no in &v.not_back {
        named.insert(&no.path);
        out.push(not_back(no));
    }
    if let Some(run) = run.filter(|r| r.takes_back.is_some() && ended) {
        named.extend(run.refused.iter().map(|r| r.path.as_str()));
        out.extend(run.refused.iter().map(not_back));
    } else if let Some(run) = run {
        let same = run
            .refused
            .iter()
            .all(|r| matches!(r.refused, NoUndo::Changed | NoUndo::NewWriter));
        let (done, _) = counts(run);
        for (at, file) in run.files.iter().enumerate() {
            let path = file.path.as_str();
            let group = if at >= done && !ended {
                Group::NotYet
            } else if refused(run, path).is_none() {
                Group::Back
            } else if same {
                Group::Changed
            } else {
                Group::NotUndone
            };
            let end = match (group, refused(run, path)) {
                _ if file.private => rows::plain("private file"),
                (Group::Back, _) if ended => End {
                    sign: Sign::Icon("circle-check", Tone::Ok),
                    ..rows::plain("done")
                },
                (Group::NotUndone | Group::Changed, Some(no)) => rows::cannot(no),
                _ => End::default(),
            };
            let of_card = card.and_then(|c| c.files.iter().find(|f| f.path == path));
            let tick = match of_card.filter(|f| ended && can(f)) {
                Some(f) if group != Group::Back => box_of(v.on(f, ctx, Some(run))),
                _ if group == Group::NotUndone || group == Group::Changed => Tick::Dash,
                _ => Tick::Room,
            };
            named.insert(path);
            out.push(Item {
                path: if path.is_empty() {
                    no_name(at)
                } else {
                    path.to_owned()
                },
                group,
                tick,
                end,
                off: false,
            });
        }
        if !ended {
            out.sort_by_key(|i| i.group == Group::NotYet);
            return out;
        }
    }
    let all_away = card.is_some_and(|c| elsewhere(c).is_some());
    let files = card.map(|c| c.files.as_slice()).unwrap_or_default();
    for f in files.iter().filter(|f| !named.contains(f.path.as_str())) {
        let unsaved = ctx.unsaved(f);
        let group = if !can(f) {
            Group::Cannot
        } else if v.changed(f) {
            Group::Changed
        } else if rows::looks_first(f, unsaved) {
            Group::First
        } else {
            Group::Comes
        };
        out.push(Item {
            path: f.path.clone(),
            group,
            tick: if group == Group::Cannot {
                Tick::Dash
            } else {
                box_of(v.on(f, ctx, run))
            },
            end: match group {
                Group::Changed => rows::cannot(&NoUndo::Changed),
                Group::Cannot if all_away => End::default(),
                _ => rows::mark(f, unsaved),
            },
            off: group == Group::Cannot,
        });
    }
    out.sort_by_key(|i| match i.group {
        Group::NotBack | Group::NotUndone => 0,
        Group::Changed => 1,
        Group::First => 2,
        Group::Comes => 3,
        Group::Back => 4,
        _ => 5,
    });
    out
}

/// The files of GROUP in the card V.
pub(super) fn paths(
    v: &CardView,
    card: &Card,
    run: Option<&UndoRun>,
    ctx: &Ctx,
    group: Group,
) -> Vec<String> {
    let all = items(v, Some(card), run, ctx).into_iter();
    all.filter(|i| i.group == group).map(|i| i.path).collect()
}

/// The row of a file that a take-back did not write, because of NO.
fn not_back(no: &FileRefusal) -> Item {
    Item {
        path: no.path.clone(),
        group: Group::NotBack,
        tick: Tick::Dash,
        end: rows::cannot(&no.refused),
        off: false,
    }
}

fn box_of(on: bool) -> Tick {
    if on { Tick::On } else { Tick::Off }
}

/// The branch that has all the changes of CARD, when it is not the one of now.
fn elsewhere(card: &Card) -> Option<&str> {
    let branch = |f: &CardFile| match &f.no_undo {
        Some(NoUndo::OtherBranch { branch }) => Some(branch.clone()),
        _ => None,
    };
    let first = card.files.first().and_then(branch)?;
    let all = card
        .files
        .iter()
        .all(|f| branch(f).as_ref() == Some(&first));
    match &card.files.first()?.no_undo {
        Some(NoUndo::OtherBranch { branch }) if all => Some(branch),
        _ => None,
    }
}

/// Whether GROUP is open before the user opens or closes it, in a list of N files.
fn opens(group: Group, n: usize, run: Option<&UndoRun>) -> bool {
    match (group, run.map(|r| r.run)) {
        (Group::Back, Some(RunState::Running { .. } | RunState::Stopped { .. })) => false,
        (Group::First, Some(_)) => run.is_none_or(|r| r.refused.is_empty()),
        (Group::Cannot, Some(_)) => false,
        (Group::First | Group::Changed | Group::NotUndone | Group::NotYet | Group::NotBack, _) => {
            true
        }
        _ => n <= MANY,
    }
}

/// What the card V shows: GOT is the hub's card, and TURNS are the turns of its session.
pub(super) fn shown(
    v: &CardView,
    got: &Got,
    run: Option<&UndoRun>,
    turns: &Got,
    ctx: &Ctx,
) -> Shown {
    let card = got.card();
    let items = items(v, card, run, ctx);
    let mut page = blank_page();
    page.heading.0 = heading(v, card, run, turns, ctx.agent);
    let asks = v.asks.as_ref();
    page.ask.0 = asks.map(|_| asks_back(&ctx.agent.name, "undo.take-back-yes"));
    let live = run.is_some_and(|r| !matches!(r.run, RunState::Done { .. }));
    if items.is_empty() && !live {
        page.empty.0 = Some(match (card, &got.failed) {
            (Some(_), _) => nothing(v, turns, ctx.agent),
            (None, why) => super::unread(why.as_deref()),
        });
        page.strip.0 = ctx.away_strip(got.at);
        page.said = said_of_empty(&page);
        return Shown::of(page);
    }
    let n = items.len();
    let open = |group| {
        let own = ctx.open.get(&group).copied();
        own.unwrap_or_else(|| opens(group, n, run))
    };
    let listed = n > 1 || live;
    let mut list = if listed {
        rows::listed(&items, !live, open)
    } else {
        Vec::new()
    };
    if let Some(card) = card.filter(|c| c.commands > 0 && listed && run.is_none()) {
        // under the files, as the last row
        list.push(super::note(&commands(&ctx.agent.name, card.commands)));
    }
    let first = || {
        let mut files = list.iter().map(|(p, _)| p);
        files.find(|p| matches!(p, Pick::File(_))).cloned()
    };
    let picked = ctx
        .pick
        .filter(|p| list.iter().any(|(o, _)| o == *p))
        .cloned()
        .or_else(first)
        .or_else(|| list.first().map(|(p, _)| p.clone()));
    let at = match &picked {
        Some(Pick::File(path)) => items.iter().find(|i| i.path == *path),
        Some(Pick::Group(_) | Pick::Note) => ctx
            .last
            .and_then(|l| items.iter().find(|i| i.path == *l))
            .or(items.first()),
        None => items.first(),
    };
    let file = at.and_then(|i| card?.files.iter().find(|f| f.path == i.path));
    // the text of a file that is private now shows no more
    let hidden =
        |i: &Item| run.is_some_and(|r| r.files.iter().any(|f| f.private && f.path == i.path));
    let file = file.filter(|_| !at.is_some_and(hidden));
    page.list = listed;
    let on = card.map_or(0, |c| c.files.iter().filter(|f| v.on(f, ctx, run)).count());
    page.strip.0 = ctx
        .away_strip(got.at)
        .or_else(|| run.and_then(run_strip))
        .or_else(|| (!v.not_back.is_empty()).then(|| left_behind(&v.not_back)))
        .or_else(|| away_branch(card?, ctx.agent));
    let lost = card.map_or(0, |c| {
        let lost = |f: &&CardFile| rows::for_good(&f.parts) && v.on(f, ctx, run);
        c.files.iter().filter(lost).count()
    });
    page.foot.0 = foot(card, run, &items, (on, lost), ctx);
    page.head.0 = at.map(|i| head(i, file, run, v, ctx));
    if listed && !live {
        page.text_foot.0 = at.map(|i| text_foot(i, run, on, ctx));
    }
    let lines = match (file, at) {
        (Some(f), Some(i)) if i.group != Group::Back => text::of_card(f, ctx.tab),
        (_, Some(i)) => vec![no_text(i.group)],
        _ => Vec::new(),
    };
    page.said = said(&page, on, n);
    Shown {
        file: at.map(|i| i.path.clone()),
        page,
        rows: list,
        picked,
        lines,
    }
}

fn no_text(group: Group) -> Row {
    let words = match group {
        Group::Back => "The old text is back.",
        Group::NotYet => "This file is not done yet.",
        _ => "drgnx has no text to show here.",
    };
    (super::page::LineLook::Words(words.to_owned()), None)
}

fn said_of_empty(page: &Page) -> String {
    let empty = page.empty.0.as_ref();
    empty.map_or_else(String::new, |e| format!("{} {}", e.title, e.words))
}

/// What a screen reader says when the card changes.
fn said(page: &Page, on: usize, n: usize) -> String {
    match &page.strip.0 {
        Some(strip) => words(&strip.words),
        None => format!("{on} of {n} files selected."),
    }
}

fn words(runs: &Runs) -> String {
    runs.iter().map(|(_, w)| w.as_str()).collect()
}

/// The time of the choice of V, from the turns of its session.
fn when(v: &CardView, turns: &Got, agent: &Agent) -> String {
    let all = turns
        .turns()
        .map(|t| t.turns.as_slice())
        .unwrap_or_default();
    let of = match v.choice {
        Choice::Turn(turn) => all.iter().find(|t| t.turn == turn),
        Choice::Step(entry) => all.iter().rev().find(|t| t.entry <= entry),
        Choice::Session => {
            let from = all.first().map(|t| crate::agents::clock(t.at));
            let last = all.last().map(|t| t.at);
            let to = if agent.works {
                last
            } else {
                last.map(|l| l.max(agent.since))
            };
            let to = to.map(crate::agents::clock);
            return match (from, to) {
                (Some(from), Some(to)) if !from.is_empty() && !to.is_empty() => {
                    format!("the session from {from} to {to}")
                }
                _ => "the whole session".to_owned(),
            };
        }
    };
    let at = of
        .map(|t| crate::agents::clock(t.at))
        .filter(|t| !t.is_empty());
    match (v.choice, at) {
        (Choice::Step(_), Some(at)) => format!("one step, {at}"),
        (Choice::Step(_), None) => "one step".to_owned(),
        (_, Some(at)) => format!("the turn of {at}"),
        (_, None) => "one turn".to_owned(),
    }
}

fn heading(
    v: &CardView,
    card: Option<&Card>,
    run: Option<&UndoRun>,
    turns: &Got,
    agent: &Agent,
) -> Heading {
    let mut rest = format!(" \u{b7} {}", when(v, turns, agent));
    let files = match (run, card) {
        (Some(run), card) => {
            let more = card.map_or(0, |c| {
                let new = |f: &&CardFile| !run.files.iter().any(|r| r.path == f.path);
                c.files.iter().filter(new).count()
            });
            v.total.max(run.files.len() + more)
        }
        (None, Some(card)) => card.files.len(),
        (None, None) => 0,
    };
    if files > 0 {
        rest.push_str(&format!(" \u{b7} {}", plural(files, "file")));
    }
    Heading {
        sign: agent.sign.clone(),
        number: agent.number,
        title: "Undo agent\u{2019}s work".to_owned(),
        who: agent.name.clone(),
        rest,
        narrow: String::new(),
    }
}

fn nothing(v: &CardView, turns: &Got, agent: &Agent) -> Empty {
    let undone = |t: &TurnUndo| matches!(t, TurnUndo::Undone { .. });
    let all = turns
        .turns()
        .map(|t| t.turns.as_slice())
        .unwrap_or_default();
    let back = match v.choice {
        Choice::Turn(turn) => all.iter().any(|t| t.turn == turn && undone(&t.undo)),
        Choice::Step(entry) => {
            let of = all.iter().rev().find(|t| t.entry <= entry);
            of.is_some_and(|t| undone(&t.undo))
        }
        Choice::Session => all.iter().any(|t| undone(&t.undo)),
    };
    let words = if v.total > 0 {
        match v.total {
            1 => "The file has the old text already.".to_owned(),
            n => format!("All {n} files have the old text already."),
        }
    } else if back {
        "All files have the old text already.".to_owned()
    } else {
        let what = match v.choice {
            Choice::Step(_) => "step",
            Choice::Turn(_) => "turn",
            Choice::Session => "session",
        };
        format!("{} changed no file in this {what}.", agent.name)
    };
    Empty {
        icon: "circle-check",
        title: "Nothing to undo".to_owned(),
        words,
        button: Some(super::close("Close")),
    }
}

fn commands(name: &str, n: u32) -> String {
    format!(
        "{name} also ran {}. drgnx cannot see what they changed in secret files, in files that git ignores, in other repositories, and outside this folder.",
        plural(n as usize, "command")
    )
}

fn btn(cmd: &'static str, words: &str, kind: Kind) -> Btn {
    Btn {
        cmd,
        words: words.to_owned(),
        kind,
        ..Btn::default()
    }
}

/// The way out of a card that undid nothing yet.
fn cancel() -> Btn {
    Btn {
        kind: Kind::Flat,
        ..super::close("Cancel")
    }
}

fn warns(lead: &str, rest: &str) -> Strip {
    Strip {
        sign: Sign::Icon("triangle-alert", Tone::Warn),
        words: told(lead, rest),
        ..Strip::default()
    }
}

/// All the changes are on another branch.
fn away_branch(card: &Card, agent: &Agent) -> Option<Strip> {
    let branch = elsewhere(card)?;
    let now = agent.branch.as_ref();
    let now = now
        .map(|b| format!("You are on {b} now."))
        .unwrap_or_default();
    let mut narrow = told(
        &format!("{} changed these files on another branch:", agent.name),
        "",
    );
    narrow.push((Ink::Strong, format!("\n{branch}\n")));
    narrow.push((Ink::Plain, now.clone()));
    Some(Strip {
        narrow,
        ..warns(
            &format!("{} changed these files on {branch}.", agent.name),
            &now,
        )
    })
}

/// What is so with the undo RUN, when it is not simply done.
fn run_strip(run: &UndoRun) -> Option<Strip> {
    let (done, of) = counts(run);
    let back = run.takes_back.is_some();
    let progress = Some((done as u32, of as u32));
    match run.run {
        RunState::Running { .. } => {
            let does = if back { "Putting back" } else { "Undoing" };
            Some(Strip {
                sign: Sign::Icon("rotate-ccw", Tone::Plain),
                words: told(&format!("{does} {done} of {of} files."), ""),
                buttons: vec![btn("undo.stop", "Stop", Kind::Plain)],
                progress,
                ..Strip::default()
            })
        }
        RunState::Stopped { why, .. } => {
            let what = if back { "take back" } else { "undo" };
            let at = format!("{done} of {of} files.");
            let (lead, rest, narrow) = match why {
                StopWhy::You => (format!("You stopped this {what} at {at}"), "", None),
                StopWhy::Crash => (
                    format!("This {what} stopped at {at}"),
                    "It does not go on alone.",
                    None,
                ),
                StopWhy::Disk => (
                    format!("The disk is full. This {what} stopped at {at}"),
                    "",
                    Some(format!("The disk is full. Stopped at {at}")),
                ),
            };
            let mut go = btn("undo.continue", "Continue", Kind::Plain);
            ENTER.clone_into(&mut go.key);
            let mut buttons = vec![go];
            if !back {
                buttons.push(btn("undo.take-back", "Take back", Kind::Flat));
            }
            Some(Strip {
                narrow: told(narrow.as_ref().unwrap_or(&lead), ""),
                buttons,
                progress,
                ..warns(&lead, rest)
            })
        }
        RunState::Done { .. } if run.refused.is_empty() => None,
        RunState::Done { .. } => {
            let good = done.saturating_sub(run.refused.len());
            Some(refusals(&run.refused, Some(good), back))
        }
    }
}

/// The reasons that say the same to the user.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Why {
    Changed,
    Step,
    Open,
    Disk,
    Other,
}

fn why_of(no: &NoUndo) -> Why {
    match no {
        NoUndo::Changed | NoUndo::NewWriter => Why::Changed,
        NoUndo::StepRuns => Why::Step,
        NoUndo::OpenForWriting => Why::Open,
        NoUndo::NoPermission | NoUndo::Io { .. } => Why::Disk,
        _ => Why::Other,
    }
}

/// The one reason of all files REFUSED.
fn one_why(refused: &[FileRefusal]) -> Why {
    let mut all = refused.iter().map(|r| why_of(&r.refused));
    let first = all.next().unwrap_or(Why::Other);
    if all.all(|w| w == first) {
        first
    } else {
        Why::Other
    }
}

/// A take-back did not write the files REFUSED.
fn left_behind(refused: &[FileRefusal]) -> Strip {
    refusals(refused, None, true)
}

/// An undo is done, but not with the files REFUSED. GOOD files were written; none: nobody knows how many.
fn refusals(refused: &[FileRefusal], good: Option<usize>, back: bool) -> Strip {
    let (n, why) = (refused.len(), one_why(refused));
    let done = if back { "put back" } else { "undone" };
    if good == Some(0) && n == 1 {
        let rest = match why {
            Why::Changed => "The file changed just now.",
            Why::Step => "An agent\u{2019}s step still runs. Undo works when it ends.",
            Why::Open => "The file is open in another program.",
            Why::Disk => "The file could not be written.",
            Why::Other => "",
        };
        return warns(&format!("Nothing was {done}."), rest);
    }
    let files = plural(n, "file");
    let (are, were) = if n == 1 {
        ("is", "was")
    } else {
        ("are", "were")
    };
    let lead = match why {
        Why::Changed => format!("{files} changed just now and {were} not {done}."),
        Why::Step => format!("{files} {were} not {done}: an agent\u{2019}s step still runs."),
        Why::Open => format!("{files} {are} open in another program and {were} not {done}."),
        Why::Disk => format!("{files} could not be written."),
        Why::Other => format!("{files} {were} not {done}."),
    };
    let text = if back { "agent\u{2019}s" } else { "old" };
    let rest = match good {
        None => String::new(),
        Some(0) => format!("Nothing was {done}."),
        Some(1) => format!("The other one has the {text} text again."),
        Some(g) => format!("The other {g} have the {text} text again."),
    };
    let strip = warns(&lead, &rest);
    if why == Why::Other {
        return strip;
    }
    Strip {
        narrow: told(&lead, ""),
        ..strip
    }
}

/// The button that undoes what is selected: ON files, of which some were refused AGAIN.
fn go(on: usize, again: bool, one: bool, ctx: &Ctx) -> Btn {
    let words = match (again, one) {
        (true, true) => "Try again".to_owned(),
        (true, false) => format!("Try again: {}", plural(on, "file")),
        (false, _) => format!("Undo {}", plural(on, "file")),
    };
    Btn {
        key: ctx.key("undo.start"),
        off: on == 0 || ctx.busy || ctx.away,
        ..btn("undo.start", &words, Kind::Primary)
    }
}

/// Whether a selected file of ITEMS was refused by the disk or by another program.
fn tries_again(items: &[Item], run: Option<&UndoRun>) -> bool {
    let refused = |i: &&Item| {
        let no = run.and_then(|r| refused(r, &i.path));
        i.tick == Tick::On && no.is_some_and(|n| matches!(why_of(n), Why::Open | Why::Disk))
    };
    items.iter().any(|i| refused(&i))
}

/// ON files are selected, and nobody can take back the undo of LOST of them.
fn foot(
    card: Option<&Card>,
    run: Option<&UndoRun>,
    items: &[Item],
    (on, lost): (usize, usize),
    ctx: &Ctx,
) -> Foot {
    let words = |w: &str| vec![(Ink::Plain, w.to_owned())];
    if let Some(run) = run {
        let (done, of) = counts(run);
        let left = of.saturating_sub(done);
        return match run.run {
            RunState::Running { .. } => Foot {
                words: words("Stop ends after the file that it writes now."),
                ..Foot::default()
            },
            RunState::Stopped {
                why: StopWhy::Disk, ..
            } => Foot {
                words: words("Make room on the disk first. No file is half written."),
                ..Foot::default()
            },
            RunState::Stopped { .. } if run.takes_back.is_some() => Foot {
                words: words(&format!(
                    "Continue puts the text back into the other {left}."
                )),
                ..Foot::default()
            },
            RunState::Stopped { .. } => Foot {
                words: words(&format!(
                    "Continue undoes the other {left}. Take back puts {}\u{2019}s text into the {done} again.",
                    ctx.agent.name
                )),
                ..Foot::default()
            },
            RunState::Done { .. } => after(run, items, on, ctx),
        };
    }
    let Some(card) = card else {
        return Foot::default();
    };
    let n = card.files.len();
    if !card.files.iter().any(can) {
        let mut foot = Foot {
            buttons: vec![super::close("Close")],
            ..Foot::default()
        };
        if elsewhere(card).is_none() {
            foot.words = words("No file can be undone from here.");
        }
        return foot;
    }
    let buttons = vec![cancel(), go(on, false, n == 1, ctx)];
    if n == 1 {
        let for_good = card.files.iter().any(|f| rows::for_good(&f.parts));
        return Foot {
            words: words(if for_good {
                "You cannot take this undo back."
            } else {
                "You can take the undo back."
            }),
            buttons,
            ..Foot::default()
        };
    }
    let count = (Ink::Strong, format!("{on} of {n}"));
    let back = match lost {
        0 => "You can take the undo back.".to_owned(),
        n => format!("{n} of them cannot be taken back."),
    };
    Foot {
        words: vec![
            count.clone(),
            (Ink::Plain, format!(" files selected. {back}")),
        ],
        narrow: vec![count],
        buttons,
        ..Foot::default()
    }
}

/// The foot of a card whose undo RUN is done.
fn after(run: &UndoRun, items: &[Item], on: usize, ctx: &Ctx) -> Foot {
    let wrote = counts(run).0 > run.refused.len();
    let mut back = btn("undo.take-back", "Take the undo back", Kind::Flat);
    back.off = ctx.busy || ctx.away;
    let mut short = back.clone();
    "Take back".clone_into(&mut short.words);
    let can_back = wrote && run.takes_back.is_none();
    let again = tries_again(items, Some(run));
    let one = items.len() == 1;
    let mut buttons = Vec::new();
    let mut narrow_buttons = Vec::new();
    if can_back {
        buttons.push(back.clone());
        narrow_buttons.push(if on > 0 { short } else { back });
    }
    buttons.push(super::close("Close"));
    if on > 0 {
        buttons.push(go(on, again, one, ctx));
        if !can_back {
            narrow_buttons.push(super::close("Close"));
        }
        narrow_buttons.push(go(on, again, one, ctx));
    } else {
        narrow_buttons.push(super::close("Close"));
    }
    let free = items.iter().any(|i| i.tick == Tick::Off);
    let words = match one_why(&run.refused) {
        _ if on > 0 || !free => "",
        Why::Disk => "Select a file to try again.",
        _ => "Select a file to undo it too.",
    };
    let words = if words.is_empty() {
        Runs::new()
    } else {
        vec![(Ink::Plain, words.to_owned())]
    };
    Foot {
        words,
        buttons,
        narrow_buttons,
        ..Foot::default()
    }
}

/// The foot of a page that shows only the text of the file ITEM.
fn text_foot(item: &Item, run: Option<&UndoRun>, on: usize, ctx: &Ctx) -> Foot {
    let again = run.and_then(|r| refused(r, &item.path));
    let again = again.is_some_and(|n| matches!(why_of(n), Why::Open | Why::Disk));
    let tick = match item.tick {
        Tick::On | Tick::Off if again => {
            let words = "Try this file again";
            Some((item.tick == Tick::On, words, words))
        }
        Tick::On | Tick::Off => Some((item.tick == Tick::On, "Undo this file", "This file")),
        _ => None,
    };
    let mut buttons = vec![if run.is_some() {
        super::close("Close")
    } else {
        cancel()
    }];
    if run.is_none() || on > 0 {
        buttons.push(go(on, again, false, ctx));
    }
    Foot {
        tick,
        buttons,
        ..Foot::default()
    }
}

fn head(
    item: &Item,
    file: Option<&CardFile>,
    run: Option<&UndoRun>,
    v: &CardView,
    ctx: &Ctx,
) -> FileHead {
    let agent = ctx.agent;
    let (name, folder) = if item.path.starts_with('\0') {
        ("private file".to_owned(), String::new())
    } else {
        rows::split(&item.path)
    };
    let mut head = FileHead {
        icon: rows::icon_of(&item.path),
        name,
        folder,
        ..FileHead::default()
    };
    if item.group == Group::Back {
        return head;
    }
    let on_branch = agent.branch.as_deref();
    let no = run.and_then(|r| refused(r, &item.path));
    let left = v.not_back.iter().find(|r| r.path == item.path);
    let no = no.or(left.map(|r| &r.refused));
    let no = no.or(file.and_then(|f| f.no_undo.as_ref()));
    if let Some(no) = no {
        head.reasons
            .extend(rows::cannot_reason(no, &agent.name, on_branch));
    }
    let Some(file) = file else {
        return head;
    };
    head.lines = rows::lines_of(file);
    if file.no_undo.is_some() {
        return head;
    }
    if no.is_none() && v.changed(file) {
        head.reasons.push(rows::changed_reason());
    }
    let more = rows::card_reasons(file, ctx.unsaved(file), &agent.session, &agent.name);
    head.reasons.extend(more);
    head
}

/// Lines of the undo changed since, and a take-back takes those changes too.
/// YES is the command that does it.
pub(super) fn asks_back(name: &str, yes: &'static str) -> Question {
    Question {
        title: "Take the undo back?".to_owned(),
        words: vec![(
            Ink::Plain,
            format!(
                "Some of its lines changed again after the undo. {name}\u{2019}s text comes back there, and the later changes go."
            ),
        )],
        text: Vec::new(),
        after: "They stay in Kept texts.".to_owned(),
        buttons: vec![
            btn("review.no", "Cancel", Kind::Plain),
            btn(yes, "Take back", Kind::Danger),
        ],
    }
}
