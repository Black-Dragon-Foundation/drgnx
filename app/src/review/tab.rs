//! The tab "Review": which files of an agent are not reviewed yet, the text of the selected one, and what the user is asked
//! before a text of another writer goes. Pure: the hub's answers and what the user chose go in, and what [`super::page`]
//! draws comes out.
//!
//! Each act names the text that the user saw by its hash and its lines. The hub refuses it when the file has another text.

use std::collections::BTreeSet;

use mynd::Ink;
use runstav::methods::review::{
    FileKind, LineRange, NoUndo, ReviewFiles, ReviewItem, ReviewPart, ReviewProof, ReviewRow,
    ReviewText, ReviewWriter,
};
use serde_json::{Value, json};

use super::feed::Got;
use super::page::{
    Btn, Empty, FileHead, Foot, Heading, Kind, Question, Reason, Sign, Tick, Tone, blank_page,
};
use super::rows::{self, Group, Item, Pick, told};
use super::text::{self, Change};
use super::{Ctx, Shown};
use crate::parts::plural;

/// What an act that the hub refused was to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Did {
    Kept,
    Undone,
    PutBack,
}

/// A question that stands over the page, with the call that each yes makes.
#[derive(Clone, Debug)]
pub(super) struct Asks {
    pub question: Question,
    pub method: &'static str,
    pub yes: Value,
    /// The lines of other writers stay.
    pub leave: Option<Value>,
}

/// The state of a review that is not the hub's.
#[derive(Clone, Debug, Default)]
pub(super) struct TabView {
    /// The reviewed changes show too.
    pub all: bool,
    /// The change that the keys act on, in the file with this path.
    pub on: Option<(String, Change)>,
    /// The file with this path was refused.
    pub said: Option<(String, Did, NoUndo)>,
    pub asks: Option<Box<Asks>>,
}

impl TabView {
    /// The change of TEXT that the keys act on: the one that the user chose, or, when it is gone, the next one.
    pub fn on(&self, text: &ReviewText) -> Option<Change> {
        let changes = self.changes(text);
        let chosen = self.on.as_ref().filter(|(path, _)| *path == text.path);
        let Some((_, chosen)) = chosen else {
            let open = |c: &&Change| match c {
                Change::Name => name_open(text),
                Change::Part(i) => text.parts.get(*i).is_some_and(is_open),
            };
            return changes.iter().find(open).or(changes.first()).copied();
        };
        let next = changes.iter().find(|c| *c >= chosen);
        next.or(changes.last()).copied()
    }

    /// The change after the one that the keys act on, or the one BEFORE it.
    pub fn step(&self, text: &ReviewText, before: bool) -> Option<Change> {
        let changes = self.changes(text);
        let on = self.on(text)?;
        let at = changes.iter().position(|c| *c == on)?;
        let to = if before { at.checked_sub(1)? } else { at + 1 };
        changes.get(to).copied()
    }

    /// The changes of TEXT that show. In a file with nothing left to review all of them do.
    fn changes(&self, text: &ReviewText) -> Vec<Change> {
        text::changes(text, self.shows_all(text), name_open(text))
    }

    fn shows_all(&self, text: &ReviewText) -> bool {
        self.all || text::open_parts(text).next().is_none()
    }
}

fn is_open(part: &ReviewPart) -> bool {
    part.state == runstav::methods::review::PartState::Open
}

/// The hub has no state of a name of its own: it is open while a change of the lines is.
fn name_open(text: &ReviewText) -> bool {
    text.name.is_some() && text::open_parts(text).next().is_some()
}

fn btn(cmd: &'static str, words: &str, kind: Kind, off: bool) -> Btn {
    Btn {
        cmd,
        words: words.to_owned(),
        kind,
        off,
        ..Btn::default()
    }
}

fn range(part: &ReviewPart) -> LineRange {
    part.now
}

/// Whether an undo of PART can be made at all.
fn has_old(part: &ReviewPart) -> bool {
    part.proof != ReviewProof::NoState
}

/// Whether an undo of PART asks first.
fn asks_first(part: &ReviewPart) -> bool {
    of_others(part) || part.no_take_back
}

/// Whether PART has, or can have, the text of another writer.
fn of_others(part: &ReviewPart) -> bool {
    part.mixed || part.proof == ReviewProof::During
}

fn also<'a>(parts: impl IntoIterator<Item = &'a ReviewPart>) -> BTreeSet<u64> {
    let parts = parts.into_iter();
    parts.flat_map(|p| p.also.iter().copied()).collect()
}

/// The parameters of a Keep of ITEMS.
pub(super) fn keeps(session: &str, items: &[ReviewItem]) -> Value {
    json!({ "session": session, "items": items })
}

/// The file TEXT as the user saw it: all of it that is not reviewed.
pub(super) fn whole(text: &ReviewText) -> ReviewItem {
    ReviewItem {
        path: text.path.clone(),
        hash: text.hash.clone(),
        parts: text::open_parts(text).map(range).collect(),
        name: name_open(text).then_some(true),
    }
}

/// The one CHANGE of TEXT, as the user saw it.
pub(super) fn one(text: &ReviewText, change: Change) -> Option<ReviewItem> {
    let parts = match change {
        Change::Name => Vec::new(),
        Change::Part(i) => vec![range(text.parts.get(i)?)],
    };
    Some(ReviewItem {
        path: text.path.clone(),
        hash: text.hash.clone(),
        parts,
        name: (change == Change::Name).then_some(true),
    })
}

fn undoes(session: &str, item: &ReviewItem, also: &BTreeSet<u64>, with: &[ReviewItem]) -> Value {
    json!({
        "session": session,
        "path": item.path,
        "hash": item.hash,
        "parts": item.parts,
        "name": item.name,
        "also": also,
        "with": with,
    })
}

/// An act is done at once, or the user is asked first.
pub(super) enum Act {
    Call(&'static str, Value),
    Ask(Box<Asks>),
}

/// What an undo of CHANGE of TEXT does; none when it cannot be undone.
pub(super) fn undo_one(text: &ReviewText, change: Change, ctx: &Ctx) -> Option<Act> {
    let item = one(text, change)?;
    let session = &ctx.agent.session;
    let part = match change {
        Change::Name => None,
        Change::Part(i) => Some(text.parts.get(i)?),
    };
    if text.no_undo.is_some() || part.is_some_and(|p| !is_open(p) || !has_old(p)) {
        return None;
    }
    if change == Change::Name && !name_open(text) {
        return None;
    }
    let call = undoes(session, &item, &also(part), &[]);
    let Some(part) = part.filter(|p| asks_first(p)) else {
        return Some(Act::Call("review/undo", call));
    };
    Some(Act::Ask(Box::new(Asks {
        question: question_of(text, part, ctx),
        method: "review/undo",
        yes: call,
        leave: None,
    })))
}

/// What "Undo file" does with TEXT; none when nothing of it can be undone.
pub(super) fn undo_file(text: &ReviewText, ctx: &Ctx) -> Option<Act> {
    if text.no_undo.is_some() {
        return None;
    }
    let open: Vec<&ReviewPart> = text::open_parts(text).filter(|p| has_old(p)).collect();
    if open.is_empty() {
        return None;
    }
    let session = &ctx.agent.session;
    let item = |parts: &[&ReviewPart]| ReviewItem {
        parts: parts.iter().map(|p| range(p)).collect(),
        ..whole(text)
    };
    let asks: Vec<&ReviewPart> = open.iter().copied().filter(|p| asks_first(p)).collect();
    let all = undoes(session, &item(&open), &also(open.iter().copied()), &[]);
    if asks.is_empty() {
        return Some(Act::Call("review/undo", all));
    }
    let rest: Vec<&ReviewPart> = open.iter().copied().filter(|p| !asks_first(p)).collect();
    let leave = (!rest.is_empty() || name_open(text))
        .then(|| undoes(session, &item(&rest), &BTreeSet::new(), &[]));
    Some(Act::Ask(Box::new(Asks {
        question: question_of_file(text, &asks, leave.is_some(), ctx),
        method: "review/undo",
        yes: all,
        leave,
    })))
}

/// The undo of TEXT together with OLD, the file that is at its old place.
pub(super) fn undo_both(text: &ReviewText, old: &ReviewText, ctx: &Ctx) -> Option<Act> {
    if text.no_undo.is_some() || old.no_undo.is_some() {
        return None;
    }
    let with = whole(old);
    let parts: Vec<&ReviewPart> = text::open_parts(text).collect();
    let others: Vec<&ReviewPart> = text::open_parts(old).collect();
    if parts.iter().chain(&others).any(|p| !has_old(p)) {
        return None;
    }
    let also = also(parts.iter().chain(&others).copied());
    let call = undoes(&ctx.agent.session, &whole(text), &also, &[with]);
    let asks = |of: &[&ReviewPart]| -> Vec<ReviewPart> {
        let of = of.iter().filter(|p| asks_first(p));
        of.map(|p| (*p).clone()).collect()
    };
    let (mine, his) = (asks(&parts), asks(&others));
    let mine: Vec<&ReviewPart> = mine.iter().collect();
    let his: Vec<&ReviewPart> = his.iter().collect();
    let question = match (mine.is_empty(), his.is_empty()) {
        (true, true) => return Some(Act::Call("review/undo", call)),
        (false, true) => question_of_file(text, &mine, false, ctx),
        (true, false) => question_of_file(old, &his, false, ctx),
        (false, false) => question_of_two((text, &mine), (old, &his), ctx),
    };
    Some(Act::Ask(Box::new(Asks {
        question,
        method: "review/undo",
        yes: call,
        leave: None,
    })))
}

/// The question before a take-back that takes later changes too. OPERATION is the undo and LATER are those changes.
pub(super) fn take_back_asks(operation: u64, later: &[u64], name: &str) -> Asks {
    Asks {
        question: super::card::asks_back(name, "review.yes"),
        method: "review/take-back",
        yes: json!({ "operation": operation, "also": later }),
        leave: None,
    }
}

/// What becomes of the text that goes with PARTS.
fn after<'a>(parts: impl IntoIterator<Item = &'a ReviewPart>) -> String {
    if rows::for_good(parts) {
        "Text that looks like a password or key is not kept: you cannot take this undo back."
    } else {
        "It stays in Kept texts, and you can take the undo back."
    }
    .to_owned()
}

/// The lines of PART now, as a question shows them.
fn now(part: &ReviewPart, tab: usize) -> Vec<String> {
    if let Some(mode) = part.mode {
        return vec![rows::permissions(mode.new)];
    }
    let lines = part.text.iter();
    lines.map(|l| crate::pane::shown_line(l, tab)).collect()
}

/// Whose text goes with PART, for a title and for the start of a sentence: `yours` and `Your line goes`.
fn whose(part: &ReviewPart, ctx: &Ctx) -> (String, String) {
    let line = if part.text.len() == 1 {
        "line goes"
    } else {
        "lines go"
    };
    match rows::later(part, &ctx.agent.session) {
        Some(ReviewWriter::You) => ("yours".to_owned(), format!("Your {line} too:")),
        Some(ReviewWriter::Agent { name, .. }) => (
            format!("{name}\u{2019}s"),
            format!("{name}\u{2019}s {line} too:"),
        ),
        Some(ReviewWriter::Outside) => (
            "a change outside drgnx".to_owned(),
            format!("These {line} too:").replace("These line goes", "This line goes"),
        ),
        None => (
            "a later one".to_owned(),
            format!("These {line} too:").replace("These line goes", "This line goes"),
        ),
    }
}

fn question_of(text: &ReviewText, part: &ReviewPart, ctx: &Ctx) -> Question {
    let name = &ctx.agent.name;
    let (file, _) = rows::split(&text.path);
    let gets = |what: &str| match rows::first_line(part) {
        Some(line) => format!("Line {line} of {file} gets {what}. "),
        None => format!("{file} gets its old permissions. "),
    };
    let cancel = btn("review.no", "Cancel", Kind::Plain, false);
    if part.proof == ReviewProof::During {
        let (whose, who) = match rows::other(part, &ctx.agent.session) {
            Some(ReviewWriter::Agent { name: other, .. }) => (
                format!("{other}\u{2019}s"),
                format!("{name} and {other} worked at the same time."),
            ),
            Some(ReviewWriter::You) => (
                "yours".to_owned(),
                "You changed this file at the same time.".to_owned(),
            ),
            Some(ReviewWriter::Outside) => (
                "another program\u{2019}s".to_owned(),
                "Another program changed this file at the same time.".to_owned(),
            ),
            None => (
                "another agent\u{2019}s".to_owned(),
                "Another agent worked at the same time.".to_owned(),
            ),
        };
        return Question {
            title: format!("Undo a change that may be {whose}?"),
            words: vec![
                (Ink::Plain, format!("{who} {}", gets("its old text"))),
                (Ink::Strong, "This text goes:".to_owned()),
            ],
            text: now(part, ctx.tab),
            after: after([part]),
            buttons: vec![cancel, btn("review.yes", "Undo", Kind::Danger, false)],
        };
    }
    if !part.mixed {
        return Question {
            title: "Undo this change for good?".to_owned(),
            words: vec![
                (Ink::Plain, gets("its old text")),
                (Ink::Strong, "This text goes:".to_owned()),
            ],
            text: now(part, ctx.tab),
            after: after([part]),
            buttons: vec![cancel, btn("review.yes", "Undo", Kind::Danger, false)],
        };
    }
    let (theirs, goes) = whose(part, ctx);
    Question {
        title: format!("Undo {name}\u{2019}s change and {theirs}?"),
        words: vec![
            (Ink::Plain, gets(&format!("the text from before {name}"))),
            (Ink::Strong, goes),
        ],
        text: now(part, ctx.tab),
        after: after([part]),
        buttons: vec![cancel, btn("review.yes", "Undo both", Kind::Danger, false)],
    }
}

/// The lines of PARTS, for the start of a sentence, and whether they are more than one.
fn lines_of(parts: &[&ReviewPart]) -> (String, bool) {
    let lines = parts.iter().filter_map(|p| rows::first_line(p));
    let lines: Vec<String> = lines.map(|l| l.to_string()).collect();
    let what = match (lines.len(), lines.len() < parts.len()) {
        (0, _) => "The permissions".to_owned(),
        (1, false) => format!("Line {}", lines[0]),
        (_, false) => format!("Lines {}", lines.join(", ")),
        (1, true) => format!("Line {} and the permissions", lines[0]),
        (_, true) => format!("Lines {} and the permissions", lines.join(", ")),
    };
    (what, parts.len() > 1 || lines.is_empty())
}

/// The question of a whole file, of which the parts ASKS have the text of another writer, or a text that is not kept.
/// LEAVES: the rest can be undone without them.
fn question_of_file(text: &ReviewText, asks: &[&ReviewPart], leaves: bool, ctx: &Ctx) -> Question {
    if let ([one], false) = (asks, leaves) {
        return question_of(text, one, ctx);
    }
    let (file, _) = rows::split(&text.path);
    let (theirs, own): (Vec<&ReviewPart>, Vec<&ReviewPart>) =
        asks.iter().copied().partition(|p| of_others(p));
    let mut names: Vec<String> = Vec::new();
    for part in &theirs {
        let who = match rows::later(part, &ctx.agent.session) {
            Some(ReviewWriter::You) => "you".to_owned(),
            Some(ReviewWriter::Agent { name, .. }) => name,
            Some(ReviewWriter::Outside) => "another program".to_owned(),
            None => ctx.agent.name.clone(),
        };
        if !names.contains(&who) {
            names.push(who);
        }
    }
    let mut says = String::new();
    if !theirs.is_empty() {
        let (what, many) = lines_of(&theirs);
        let are = if many { "were" } else { "was" };
        let certain = theirs.iter().all(|p| p.proof != ReviewProof::During);
        let names = names.join(" and ");
        says.push_str(&if certain {
            format!("{what} {are} changed later by {names}. ")
        } else {
            format!("{what} can have text of {names}. ")
        });
    }
    if !own.is_empty() {
        let (what, many) = lines_of(&own);
        let has = if many { "have" } else { "has" };
        says.push_str(&format!(
            "{what} {has} text that looks like a password or key. "
        ));
    }
    let them = match asks.len() {
        1 => "This text goes too:",
        _ => "These texts go too:",
    };
    let mut buttons = vec![btn("review.no", "Cancel", Kind::Plain, false)];
    if leaves {
        let words = "Leave these lines";
        buttons.push(btn("review.leave", words, Kind::Plain, false));
    }
    let yes = if theirs.is_empty() {
        "Undo all"
    } else {
        "Undo both"
    };
    buttons.push(btn("review.yes", yes, Kind::Danger, false));
    Question {
        title: format!("Undo all changes in {file}?"),
        words: vec![(Ink::Plain, says), (Ink::Strong, them.to_owned())],
        text: asks.iter().flat_map(|p| now(p, ctx.tab)).collect(),
        after: after(asks.iter().copied()),
        buttons,
    }
}

/// The question of two files that are undone together, when both have a text of another writer: it shows all of them.
fn question_of_two(
    one: (&ReviewText, &[&ReviewPart]),
    two: (&ReviewText, &[&ReviewPart]),
    ctx: &Ctx,
) -> Question {
    let (mut words, mut text) = (Vec::new(), Vec::new());
    for (of, asks) in [one, two] {
        let q = question_of_file(of, asks, true, ctx);
        let (file, _) = rows::split(&of.path);
        words.push((Ink::Strong, format!("{file}: ")));
        words.extend(q.words.into_iter().take(1));
        text.extend(q.text);
    }
    words.push((Ink::Strong, "These texts go too:".to_owned()));
    Question {
        title: "Undo all changes in both files?".to_owned(),
        words,
        text,
        after: after(one.1.iter().chain(two.1).copied()),
        buttons: vec![
            btn("review.no", "Cancel", Kind::Plain, false),
            btn("review.yes", "Undo both", Kind::Danger, false),
        ],
    }
}

/// The files of the review, in the order of the list.
pub(super) fn items(files: &ReviewFiles) -> Vec<Item> {
    let item = |row: &ReviewRow| {
        let group = rows::group_of(row);
        Item {
            path: row.path.clone(),
            group,
            tick: Tick::No,
            end: rows::review_end(row),
            off: group == Group::NotShown,
        }
    };
    let mut out: Vec<Item> = files.files.iter().map(item).collect();
    out.sort_by_key(|i| match i.group {
        Group::First => 0,
        Group::NotReviewed => 1,
        Group::Reviewed => 2,
        _ => 3,
    });
    out
}

fn is_there(v: &TabView, group: Group, ctx: &Ctx) -> bool {
    let own = ctx.open.get(&group).copied();
    own.unwrap_or(group != Group::Reviewed || v.all)
}

/// What is selected in the list of ITEMS, and the file whose text shows. When the selected file is gone, the one that is
/// at its place now is.
pub(super) fn looks_at(
    v: &TabView,
    files: &ReviewFiles,
    items: &[Item],
    ctx: &Ctx,
) -> Option<(Pick, String)> {
    let shows: Vec<&Item> = items.iter().filter(|i| is_there(v, i.group, ctx)).collect();
    match ctx.pick {
        Some(Pick::File(path)) => {
            if shows.iter().any(|i| i.path == *path) {
                return Some((Pick::File(path.clone()), path.clone()));
            }
            // all of the file was undone: its text stays, with the way back
            let row = files.files.iter().find(|r| r.path == *path);
            if row.is_some_and(|r| r.open == 0 && r.undone > 0) {
                return Some((Pick::Group(Group::Reviewed), path.clone()));
            }
        }
        Some(Pick::Group(group)) if items.iter().any(|i| i.group == *group) => {
            let there = |p: &&str| items.iter().any(|i| i.path == **p);
            let last = ctx.last.filter(there).map(str::to_owned);
            let first = || items.first().map(|i| i.path.clone());
            return Some((Pick::Group(*group), last.or_else(first)?));
        }
        _ => {}
    }
    let at = ctx.at.min(shows.len().saturating_sub(1));
    match shows.get(at) {
        Some(i) => Some((Pick::File(i.path.clone()), i.path.clone())),
        None => {
            let first = items.first()?;
            Some((Pick::Group(first.group), first.path.clone()))
        }
    }
}

/// Whether the hub shows the text of the file PATH of FILES: it does not of a private one.
pub(super) fn readable(files: &ReviewFiles, path: &str) -> bool {
    let row = files.files.iter().find(|r| r.path == path);
    row.is_some_and(|r| rows::group_of(r) != Group::NotShown)
}

/// The path that the file TEXT had, when another file is there now: its text is needed for an undo of both.
pub(super) fn taken(v: &TabView, text: &Got, files: &ReviewFiles) -> Option<String> {
    let text = text.text()?;
    let (path, _, why) = v.said.as_ref()?;
    let from = &text.name.as_ref()?.from;
    let there = files.files.iter().any(|r| r.path == *from && r.open > 0);
    (*path == text.path && *why == NoUndo::PlaceTaken && there).then(|| from.clone())
}

/// What the review V shows: GOT is the hub's list, and TEXT is the file that is looked at.
pub(super) fn shown(v: &TabView, got: &Got, text: &Got, ctx: &Ctx) -> Shown {
    let mut page = blank_page();
    page.strip.0 = ctx.away_strip(got.at);
    let agent = ctx.agent;
    let Some(files) = got.files() else {
        page.heading.0 = heading(ctx, 0, false);
        page.empty.0 = Some(super::unread(got.failed.as_deref()));
        page.said = said_of_empty(&page.empty.0);
        return Shown::of(page);
    };
    let open = files.files.iter().filter(|r| not_reviewed(r)).count();
    let count = if v.all || open == 0 {
        files.files.len()
    } else {
        open
    };
    page.heading.0 = heading(ctx, count, open > 0);
    let unnamed = rows::unnamed(files.unnamed);
    if files.files.is_empty() {
        page.empty.0 = Some(Empty {
            icon: "circle-check",
            title: "Nothing to review".to_owned(),
            words: match (&files.empty_why, &unnamed) {
                (Some(why), _) => why.clone(),
                (None, Some(more)) => {
                    format!("drgnx has no record of a change by {}. {more}", agent.name)
                }
                (None, None) => format!("{} changed no file.", agent.name),
            },
            button: Some(super::close("Close")),
        });
        page.said = said_of_empty(&page.empty.0);
        return Shown::of(page);
    }
    page.choice = if v.all { 2 } else { 1 };
    if open == 0 && !v.all {
        let mut all = all_reviewed(files);
        if let Some(more) = &unnamed {
            all.words = format!("{} {more}", all.words).trim_start().to_owned();
        }
        page.empty.0 = Some(all);
        page.said = said_of_empty(&page.empty.0);
        return Shown::of(page);
    }
    let items = items(files);
    let mut list = rows::listed(&items, false, |group| is_there(v, group, ctx));
    if let Some(more) = &unnamed {
        // under the files, as the last row
        list.push(super::note(more));
    }
    let looks = looks_at(v, files, &items, ctx);
    let path = looks.as_ref().map(|(_, path)| path.as_str());
    let row = path.and_then(|p| files.files.iter().find(|r| r.path == p));
    page.list = true;
    page.foot.0 = foot(files, open, ctx);
    page.said = match open {
        0 => "You reviewed all changes.".to_owned(),
        n => format!("{} not reviewed.", plural(n, "file")),
    };
    let mut lines = Vec::new();
    if let Some(row) = row {
        let of = text.text().filter(|t| t.path == row.path);
        page.head.0 = Some(head(v, row, of, files, ctx));
        if let Some(of) = of {
            let foot = file_foot(of, ctx);
            page.file_foot.0.clone_from(&foot);
            page.text_foot.0 = Some(foot.unwrap_or_default());
            let shows = text::Shows {
                session: &agent.session,
                name: &agent.name,
                on: v.on(of),
                all: v.shows_all(of),
                name_open: name_open(of),
                off: ctx.off(),
                tab: ctx.tab,
            };
            lines = text::of_review(of, &shows);
        } else {
            page.text_foot.0 = Some(Foot::default());
            if let Some(why) = &text.failed {
                let look = super::page::LineLook::Words(format!("The text was not read: {why}"));
                lines.push((look, None));
            }
        }
    }
    Shown {
        file: path.map(str::to_owned),
        picked: looks.as_ref().map(|(pick, _)| pick.clone()),
        page,
        rows: list,
        lines,
    }
}

fn not_reviewed(row: &ReviewRow) -> bool {
    matches!(rows::group_of(row), Group::First | Group::NotReviewed)
}

fn said_of_empty(empty: &Option<Empty>) -> String {
    let empty = empty.as_ref();
    empty.map_or_else(String::new, |e| format!("{}. {}", e.title, e.words))
}

/// COUNT files show. TASK: the second line says what the agent was to do.
fn heading(ctx: &Ctx, count: usize, task: bool) -> Heading {
    let agent = ctx.agent;
    let mut rest = String::new();
    if task && !agent.task.is_empty() {
        rest.push_str(&format!(" \u{b7} {}", agent.task));
    }
    let files = plural(count, "file");
    if count > 0 {
        rest.push_str(&format!(" \u{b7} {files}"));
    }
    Heading {
        sign: agent.sign.clone(),
        number: agent.number,
        title: format!("Review {}\u{2019}s changes", agent.name),
        who: agent.name.clone(),
        rest,
        narrow: if count > 0 { files } else { String::new() },
    }
}

fn all_reviewed(files: &ReviewFiles) -> Empty {
    let rows = files.files.iter();
    let seen: Vec<&ReviewRow> = rows
        .filter(|r| rows::group_of(r) == Group::Reviewed)
        // a file that was deleted later was neither kept nor undone
        .filter(|r| !matches!(r.no_undo, Some(NoUndo::DeletedLater { .. })))
        .collect();
    let old = seen.iter().filter(|r| r.undone > 0 && r.kept == 0).count();
    let kept = seen.len() - old;
    let mut words = Vec::new();
    if kept > 0 {
        words.push(format!("You kept {}.", plural(kept, "file")));
    }
    match old {
        0 => {}
        1 => words.push("1 file has its old text again.".to_owned()),
        n => words.push(format!("{n} files have their old text again.")),
    }
    Empty {
        icon: "circle-check",
        title: "You reviewed all changes".to_owned(),
        words: words.join(" "),
        button: Some(super::close("Close")),
    }
}

fn foot(files: &ReviewFiles, open: usize, ctx: &Ctx) -> Foot {
    if open == 0 {
        return Foot {
            words: vec![(Ink::Plain, "You reviewed all changes.".to_owned())],
            buttons: vec![super::close("Close")],
            ..Foot::default()
        };
    }
    let of = |group: Group| {
        let rows = files.files.iter();
        rows.filter(|r| rows::group_of(r) == group).count()
    };
    let more = match of(Group::First) {
        0 => " not reviewed.".to_owned(),
        1 => " not reviewed. 1 needs a look first.".to_owned(),
        n => format!(" not reviewed. {n} need a look first."),
    };
    let mut buttons = vec![btn(
        "review.undo-all",
        "Undo all\u{2026}",
        Kind::Flat,
        ctx.off(),
    )];
    let keeps = of(Group::NotReviewed);
    if keeps > 0 {
        buttons.push(Btn {
            key: ctx.key("review.keep-all"),
            ..btn(
                "review.keep-all",
                &format!("Keep {}", plural(keeps, "file")),
                Kind::Primary,
                ctx.off(),
            )
        });
    }
    Foot {
        words: vec![(Ink::Strong, plural(open, "file")), (Ink::Plain, more)],
        buttons,
        ..Foot::default()
    }
}

/// The foot of the text; none when there is nothing left to do with it.
fn file_foot(text: &ReviewText, ctx: &Ctx) -> Option<Foot> {
    let open: Vec<&ReviewPart> = text::open_parts(text).collect();
    let n = open.len() + usize::from(name_open(text));
    if n == 0 {
        return None;
    }
    let mut buttons = Vec::new();
    if text.no_undo.is_none() && open.iter().any(|p| has_old(p)) {
        let asks = open.iter().any(|p| has_old(p) && asks_first(p));
        let words = if asks {
            "Undo file\u{2026}"
        } else {
            "Undo file"
        };
        buttons.push(btn("review.undo-file", words, Kind::Plain, ctx.off()));
    }
    let keep = btn("review.keep-file", "Keep file", Kind::Plain, ctx.off());
    buttons.push(keep);
    Some(Foot {
        words: vec![(Ink::Plain, format!("{} in this file", plural(n, "change")))],
        buttons,
        ..Foot::default()
    })
}

fn reason(sign: Sign, lead: &str, rest: &str) -> Reason {
    Reason {
        sign,
        words: told(lead, rest),
        button: None,
    }
}

const WARNS: Sign = Sign::Icon("triangle-alert", Tone::Warn);
const INFO: Sign = Sign::Icon("info", Tone::Info);

fn head(
    v: &TabView,
    row: &ReviewRow,
    text: Option<&ReviewText>,
    files: &ReviewFiles,
    ctx: &Ctx,
) -> FileHead {
    let (name, folder) = rows::split(&row.path);
    let private = rows::group_of(row) == Group::NotShown;
    let bare = private || matches!(row.kind, FileKind::Binary | FileKind::Mode);
    let mut head = FileHead {
        icon: rows::icon_of(&row.path),
        name: name.clone(),
        folder,
        lines: (!bare).then_some((row.plus, row.minus)),
        reasons: Vec::new(),
    };
    if private {
        let rest = "drgnx does not show its text, and does not undo its changes.";
        head.reasons
            .push(reason(INFO, "This is a private file.", rest));
        return head;
    }
    let agent = ctx.agent;
    let said = v.said.as_ref().filter(|(path, ..)| *path == row.path);
    if let Some((_, did, why)) = said {
        head.reasons.extend(refused(*did, why, text, files, ctx));
    }
    if agent.works && agent.doing.contains(name.as_str()) {
        head.reasons.push(reason(
            INFO,
            &format!("{} works in this file now.", agent.name),
            "If the text changes first, your click changes nothing and you see the new text.",
        ));
    }
    if ctx.unsaved_at(&row.path) {
        head.reasons.push(reason(
            Sign::Dot,
            "You have text here that is not saved.",
            "It stays in its window.",
        ));
    }
    let no = row
        .no_undo
        .as_ref()
        .or(text.and_then(|t| t.no_undo.as_ref()));
    let gone = matches!(no, Some(NoUndo::DeletedLater { .. }));
    if let Some(no) = no.filter(|_| row.open > 0 || gone) {
        let on = agent.branch.as_deref();
        head.reasons
            .extend(rows::cannot_reason(no, &agent.name, on));
    }
    let Some(text) = text else {
        return head;
    };
    let open: Vec<&ReviewPart> = text::open_parts(text).collect();
    let clash = open
        .iter()
        .find(|p| p.mixed && p.proof != ReviewProof::During);
    if let Some(part) = clash {
        head.reasons.push(clashes(part, ctx));
    } else if let Some(later) = &text.later {
        head.reasons.push(rows::later_reason(&later.by));
    }
    if no.is_none() {
        let good = rows::for_good_reason(open.iter().copied());
        head.reasons.extend(good);
    }
    let doubts: Vec<ReviewPart> = open
        .iter()
        .filter(|p| matches!(p.proof, ReviewProof::During | ReviewProof::OnlyStep))
        .map(|p| (*p).clone())
        .collect();
    let certain = rows::not_certain(&doubts, false, &agent.session, &agent.name);
    head.reasons.extend(certain);
    if no.is_none() && open.iter().any(|p| !has_old(p)) {
        let old = rows::cannot_reason(&NoUndo::NoState, &agent.name, None);
        head.reasons.extend(old);
    }
    head
}

/// Another writer changed the lines of PART after the agent.
fn clashes(part: &ReviewPart, ctx: &Ctx) -> Reason {
    let name = &ctx.agent.name;
    let (place, _) = rows::place(part);
    let (who, whose) = match rows::later(part, &ctx.agent.session) {
        Some(ReviewWriter::You) => ("You".to_owned(), "your change".to_owned()),
        Some(w @ ReviewWriter::Agent { .. }) => {
            let who = rows::writer(&w);
            let whose = format!("{who}\u{2019}s change");
            (who, whose)
        }
        Some(w @ ReviewWriter::Outside) => (rows::writer(&w), "that change".to_owned()),
        None => (name.clone(), "the later change".to_owned()),
    };
    reason(
        WARNS,
        &format!("{who} changed {place} again after {name}."),
        &format!("\u{201c}Undo both\u{201d} takes {whose} away too, and keeps it in Kept texts."),
    )
}

/// The hub refused what the user wanted to do with the file.
fn refused(
    did: Did,
    why: &NoUndo,
    text: Option<&ReviewText>,
    files: &ReviewFiles,
    ctx: &Ctx,
) -> Option<Reason> {
    let agent = ctx.agent;
    match why {
        NoUndo::Changed | NoUndo::NewWriter => {
            let done = match did {
                Did::Kept => "kept",
                Did::Undone => "undone",
                Did::PutBack => "put back",
            };
            Some(reason(
                WARNS,
                "This file changed just now.",
                &format!("Nothing was {done}. Here you see its new text."),
            ))
        }
        NoUndo::PlaceTaken => {
            let from = text.and_then(|t| t.name.as_ref()).map(|n| &n.from);
            let of_agent = from.is_some_and(|f| files.files.iter().any(|r| r.path == *f));
            if !of_agent {
                return rows::cannot_reason(why, &agent.name, None);
            }
            let lead = format!("{} made a new file at the old place.", agent.name);
            Some(Reason {
                button: Some(btn(
                    "review.undo-both",
                    "Undo both files",
                    Kind::Plain,
                    ctx.off(),
                )),
                ..reason(WARNS, &lead, "Undo both files, or none.")
            })
        }
        other => rows::cannot_reason(other, &agent.name, agent.branch.as_deref()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::Agent;
    use crate::review::page::Runs;
    use runstav::methods::review::{Marks, NameChange, PartState};
    use std::collections::BTreeMap;

    /// The words of RUNS, one after the other.
    fn words(runs: &Runs) -> String {
        runs.iter().map(|(_, w)| w.as_str()).collect()
    }

    fn agent() -> Agent {
        Agent {
            session: "s".to_owned(),
            name: "Claude".to_owned(),
            task: "repair the retry".to_owned(),
            ..Agent::default()
        }
    }

    fn by(session: &str, name: &str) -> ReviewWriter {
        ReviewWriter::Agent {
            session: session.to_owned(),
            name: name.to_owned(),
        }
    }

    fn part(line: u32) -> ReviewPart {
        ReviewPart {
            now: LineRange {
                start: line,
                end: line + 1,
            },
            mode: None,
            text: vec!["now\n".to_owned()],
            before: Vec::new(),
            behind: Vec::new(),
            old: vec!["old\n".to_owned()],
            after: None,
            writers: vec![by("s", "Claude")],
            proof: ReviewProof::Recorded,
            state: PartState::Open,
            mixed: false,
            others: Vec::new(),
            also: Vec::new(),
            no_take_back: false,
        }
    }

    fn mixed(line: u32, by: ReviewWriter) -> ReviewPart {
        let mut p = part(line);
        (p.mixed, p.also) = (true, vec![u64::from(line)]);
        p.writers.push(by);
        p
    }

    fn text(path: &str, parts: Vec<ReviewPart>) -> ReviewText {
        ReviewText {
            path: path.to_owned(),
            name: None,
            kind: FileKind::Edited,
            hash: Some("h".to_owned()),
            version: 1,
            parts,
            later: None,
            no_undo: None,
        }
    }

    fn row(path: &str, open: u32) -> ReviewRow {
        ReviewRow {
            path: path.to_owned(),
            from: None,
            kind: FileKind::Edited,
            marks: Marks::default(),
            plus: 1,
            minus: 1,
            open,
            kept: 0,
            undone: 0,
            writers: vec![by("s", "Claude")],
            no_undo: None,
            hash: Some("h".to_owned()),
            no_take_back: false,
        }
    }

    fn files(rows: Vec<ReviewRow>) -> ReviewFiles {
        ReviewFiles {
            version: 1,
            unreviewed: rows.iter().filter(|r| r.open > 0).count() as u32,
            keepable: 0,
            files: rows,
            empty_why: None,
            unnamed: 0,
        }
    }

    fn with<T>(pick: Option<&Pick>, at: usize, f: impl FnOnce(&Ctx) -> T) -> T {
        let (agent, open, unsaved) = (agent(), BTreeMap::new(), BTreeSet::new());
        f(&Ctx {
            agent: &agent,
            open: &open,
            pick,
            last: None,
            at,
            unsaved: &unsaved,
            away: false,
            busy: false,
            keys: &|_| String::new(),
            tab: 4,
        })
    }

    #[test]
    fn a_plain_change_is_undone_at_once_and_a_mixed_one_asks_with_cancel_first() {
        with(None, 0, |ctx| {
            let t = text("src/a.rs", vec![part(4), mixed(7, ReviewWriter::You)]);
            let Some(Act::Call(method, call)) = undo_one(&t, Change::Part(0), ctx) else {
                panic!("it asks");
            };
            assert_eq!(method, "review/undo");
            assert_eq!(call["parts"], json!([{ "start": 4, "end": 5 }]));
            assert_eq!(call["hash"], "h");
            let Some(Act::Ask(asks)) = undo_one(&t, Change::Part(1), ctx) else {
                panic!("it does not ask");
            };
            assert_eq!(
                asks.question.title,
                "Undo Claude\u{2019}s change and yours?"
            );
            assert_eq!(
                words(&asks.question.words),
                "Line 8 of a.rs gets the text from before Claude. Your line goes too:"
            );
            assert_eq!(asks.question.buttons[0].cmd, "review.no");
            assert_eq!(asks.yes["also"], json!([7]));
        });
    }

    #[test]
    fn a_change_that_can_be_of_another_agent_names_it_in_the_question() {
        with(None, 0, |ctx| {
            let mut p = mixed(88, by("x", "Codex"));
            p.proof = ReviewProof::During;
            let t = text("Cargo.lock", vec![p]);
            let Some(Act::Ask(asks)) = undo_one(&t, Change::Part(0), ctx) else {
                panic!("it does not ask");
            };
            assert_eq!(
                asks.question.title,
                "Undo a change that may be Codex\u{2019}s?"
            );
        });
    }

    #[test]
    fn an_undo_that_cannot_be_taken_back_asks_and_says_so() {
        with(None, 0, |ctx| {
            let mut p = part(7);
            p.no_take_back = true;
            let t = text("src/a.rs", vec![part(4), p]);
            let lost = "you cannot take this undo back.";
            let Some(Act::Ask(asks)) = undo_one(&t, Change::Part(1), ctx) else {
                panic!("it does not ask");
            };
            assert_eq!(asks.question.title, "Undo this change for good?");
            assert!(asks.question.after.ends_with(lost));
            assert_eq!(asks.question.buttons[0].cmd, "review.no");
            let Some(Act::Ask(asks)) = undo_file(&t, ctx) else {
                panic!("it does not ask");
            };
            assert_eq!(
                words(&asks.question.words),
                "Line 8 has text that looks like a password or key. This text goes too:"
            );
            assert!(asks.question.after.ends_with(lost));
            let leave = asks.leave.expect("the other lines");
            assert_eq!(leave["parts"], json!([{ "start": 4, "end": 5 }]));
        });
    }

    #[test]
    fn an_undo_of_a_file_can_leave_the_lines_of_others() {
        with(None, 0, |ctx| {
            let t = text("src/a.rs", vec![part(4), mixed(7, ReviewWriter::You)]);
            let Some(Act::Ask(asks)) = undo_file(&t, ctx) else {
                panic!("it does not ask");
            };
            let buttons: Vec<&str> = asks
                .question
                .buttons
                .iter()
                .map(|b| b.words.as_str())
                .collect();
            assert_eq!(buttons, ["Cancel", "Leave these lines", "Undo both"]);
            assert_eq!(asks.yes["parts"].as_array().map(Vec::len), Some(2));
            let leave = asks.leave.expect("the other lines");
            assert_eq!(leave["parts"], json!([{ "start": 4, "end": 5 }]));
            assert_eq!(leave["also"], json!([]));
        });
    }

    #[test]
    fn a_change_with_no_old_text_is_kept_and_not_undone() {
        with(None, 0, |ctx| {
            let mut p = part(4);
            p.proof = ReviewProof::NoState;
            let t = text("src/a.rs", vec![p]);
            assert!(undo_one(&t, Change::Part(0), ctx).is_none());
            assert!(undo_file(&t, ctx).is_none());
            let foot = file_foot(&t, ctx).expect("a foot");
            assert_eq!(foot.buttons.len(), 1);
            assert_eq!(foot.buttons[0].cmd, "review.keep-file");
        });
    }

    #[test]
    fn a_new_file_at_the_old_place_is_undone_with_it() {
        with(None, 0, |ctx| {
            let mut t = text("src/b.rs", vec![part(4)]);
            t.name = Some(NameChange {
                from: "src/a.rs".to_owned(),
                to: "src/b.rs".to_owned(),
            });
            let v = TabView {
                said: Some(("src/b.rs".to_owned(), Did::Undone, NoUndo::PlaceTaken)),
                ..TabView::default()
            };
            let list = files(vec![row("src/a.rs", 1), row("src/b.rs", 1)]);
            let got = Got {
                answer: Some(std::sync::Arc::new(super::super::feed::Answer::Text(
                    t.clone(),
                ))),
                ..Got::default()
            };
            assert_eq!(taken(&v, &got, &list), Some("src/a.rs".to_owned()));
            let old = text("src/a.rs", vec![part(0)]);
            let Some(Act::Call(_, call)) = undo_both(&t, &old, ctx) else {
                panic!("it asks");
            };
            assert_eq!(call["with"][0]["path"], "src/a.rs");
            assert_eq!(call["name"], true);
            // the question shows the texts of both files that go
            t.parts = vec![mixed(4, ReviewWriter::You)];
            let mut his = mixed(0, ReviewWriter::Outside);
            his.text = vec!["from outside\n".to_owned()];
            let old = text("src/a.rs", vec![his]);
            let Some(Act::Ask(asks)) = undo_both(&t, &old, ctx) else {
                panic!("it does not ask");
            };
            assert_eq!(asks.question.text, ["now", "from outside"]);
            assert_eq!(asks.yes["also"], json!([0, 4]));
        });
    }

    #[test]
    fn a_kept_file_gives_its_place_to_the_next_and_an_undone_one_stays() {
        let v = TabView::default();
        let pick = Pick::File("b".to_owned());
        let mut kept = row("b", 0);
        kept.kept = 1;
        let list = files(vec![row("a", 1), kept, row("c", 1)]);
        let look = |list: &ReviewFiles| {
            with(Some(&pick), 1, |ctx| {
                looks_at(&v, list, &items(list), ctx).expect("a file").1
            })
        };
        assert_eq!(look(&list), "c");
        let mut undone = row("b", 0);
        undone.undone = 1;
        assert_eq!(look(&files(vec![row("a", 1), undone, row("c", 1)])), "b");
    }

    #[test]
    fn the_keys_go_on_with_the_next_change() {
        let mut t = text("a", vec![part(1), part(4), part(7)]);
        let mut v = TabView {
            on: Some(("a".to_owned(), Change::Part(1))),
            ..TabView::default()
        };
        assert_eq!(v.step(&t, false), Some(Change::Part(2)));
        t.parts[1].state = PartState::Kept { keep: 1 };
        assert_eq!(v.on(&t), Some(Change::Part(2)));
        assert_eq!(v.step(&t, true), Some(Change::Part(0)));
        v.on = Some(("another".to_owned(), Change::Part(2)));
        assert_eq!(v.on(&t), Some(Change::Part(0)));
    }
}
