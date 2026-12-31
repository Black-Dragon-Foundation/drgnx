//! The lines that a card and a review show of one file. Pure: the parts come from the hub with their texts, and nothing is
//! compared or counted here but the numbers of the lines.

use runstav::methods::review::{
    CardFile, FileKind, NameChange, PartState, ReviewPart, ReviewProof, ReviewText, ReviewWriter,
};

use super::page::{Btn, LineLook, Side, Sign, Tone};
use super::rows;
use crate::pane::shown_line;

/// The most lines that show of a file.
const MOST: usize = 5_000;

/// A change of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum Change {
    /// The name of the file.
    Name,
    /// The part with this place in the hub's answer.
    Part(usize),
}

/// A row, and the change whose heading it is.
pub(super) type Row = (LineLook, Option<Change>);

/// What the headings of a review depend on beside the hub's answer.
pub(super) struct Shows<'a> {
    pub session: &'a str,
    pub name: &'a str,
    /// The change that the keys act on.
    pub on: Option<Change>,
    /// The parts that were kept show too.
    pub all: bool,
    /// The name change is not reviewed yet.
    pub name_open: bool,
    /// No act is possible now.
    pub off: bool,
    /// The room from a tab stop to the next.
    pub tab: usize,
}

fn line(number: Option<u32>, side: Side, text: &str, tab: usize) -> Row {
    let look = LineLook::Line {
        number,
        side,
        text: shown_line(text, tab),
    };
    (look, None)
}

/// LINES of one side; FIRST is the number of the first of them.
fn lines<'a>(
    lines: &'a [String],
    first: Option<u32>,
    side: Side,
    tab: usize,
) -> impl Iterator<Item = Row> + use<'a> {
    (0u32..)
        .zip(lines.iter().take(MOST))
        .map(move |(i, l)| line(first.map(|f| f + i), side, l, tab))
}

fn words(text: String) -> Row {
    (LineLook::Words(text), None)
}

/// No more rows than a view can show.
fn at_most(mut rows: Vec<Row>) -> Vec<Row> {
    if rows.len() > MOST {
        rows.truncate(MOST);
        rows.push(words(
            "There are more changes than this view shows.".to_owned(),
        ));
    }
    rows
}

/// What an undo of FILE does with its text: the lines that go, and the lines that come back.
pub(super) fn of_card(file: &CardFile, tab: usize) -> Vec<Row> {
    let mut out = Vec::new();
    if let Some(name) = &file.name {
        out.push(words("Name".to_owned()));
        out.push(line(None, Side::Gone, &name.to, tab));
        out.push(line(None, Side::New, &name.from, tab));
    }
    if file.kind == FileKind::Binary && !file.parts.is_empty() {
        out.push(words(
            "This file is not text: the whole file changes.".to_owned(),
        ));
        return out;
    }
    for part in &file.parts {
        if let Some(mode) = part.mode {
            out.push(words("Permissions".to_owned()));
            out.push(line(None, Side::Gone, &rows::permissions(mode.new), tab));
            out.push(line(None, Side::New, &rows::permissions(mode.old), tab));
            continue;
        }
        let first = part.now.start + 1;
        let top = first.saturating_sub(part.before.len() as u32).max(1);
        let then = if part.mixed {
            "the old text"
        } else {
            "after the undo"
        };
        out.push(words(format!(
            "@@ {top} \u{b7} the file now \u{2192} {then}"
        )));
        out.extend(lines(&part.before, Some(top), Side::Same, tab));
        out.extend(lines(&part.text, Some(first), Side::Gone, tab));
        out.extend(lines(&part.old, Some(first), Side::New, tab));
        let after = first + part.old.len() as u32;
        out.extend(lines(&part.behind, Some(after), Side::Same, tab));
    }
    at_most(out)
}

/// The changes of TEXT that a view shows, in their order.
pub(super) fn changes(text: &ReviewText, all: bool, name_open: bool) -> Vec<Change> {
    let name = (text.name.is_some() && (all || name_open)).then_some(Change::Name);
    let parts = text.parts.iter().enumerate();
    let shows = |p: &ReviewPart| all || !matches!(p.state, PartState::Kept { .. });
    let parts = parts
        .filter(|(_, p)| shows(p))
        .map(|(i, _)| Change::Part(i));
    name.into_iter().chain(parts).collect()
}

/// The changes of TEXT that are not reviewed yet.
pub(super) fn open_parts(text: &ReviewText) -> impl Iterator<Item = &ReviewPart> {
    text.parts.iter().filter(|p| p.state == PartState::Open)
}

fn button(cmd: &'static str, words: &str, off: bool) -> Btn {
    Btn {
        cmd,
        words: words.to_owned(),
        off,
        ..Btn::default()
    }
}

/// The file TEXT of a review.
pub(super) fn of_review(text: &ReviewText, shows: &Shows) -> Vec<Row> {
    let mut out: Vec<Row> = Vec::new();
    for change in changes(text, shows.all, shows.name_open) {
        let below = !out.is_empty();
        let part = match change {
            Change::Name => None,
            Change::Part(i) => text.parts.get(i),
        };
        let look = heading(text, change, part, (shows, below));
        out.push((look, Some(change)));
        match (part, &text.name) {
            (Some(part), _) => out.extend(part_lines(part, text.kind, shows)),
            (None, Some(name)) => out.extend(name_lines(name, shows.tab)),
            (None, None) => {}
        }
    }
    at_most(out)
}

fn name_lines(name: &NameChange, tab: usize) -> [Row; 2] {
    [
        line(None, Side::Gone, &name.from, tab),
        line(None, Side::New, &name.to, tab),
    ]
}

fn heading(
    text: &ReviewText,
    change: Change,
    part: Option<&ReviewPart>,
    (shows, below): (&Shows, bool),
) -> LineLook {
    let off = shows.off;
    let undo = |words: &str| {
        let can = text.no_undo.is_none();
        can.then(|| button("review.undo", words, off))
    };
    let keep = || Some(button("review.keep", "Keep", off));
    let warns = Sign::Icon("triangle-alert", Tone::Warn);
    let done = Sign::Icon("circle-check", Tone::Ok);
    let (sign, note, buttons) = match part.map(|p| (&p.state, p)) {
        None if shows.name_open => (Sign::None, String::new(), vec![undo("Undo"), keep()]),
        None => (Sign::None, String::new(), Vec::new()),
        Some((PartState::Kept { .. }, _)) => (
            done,
            "kept".to_owned(),
            vec![Some(button("review.unkeep", "Not reviewed", off))],
        ),
        Some((PartState::Undone { together, .. }, _)) => (
            done,
            match together {
                Some(name) => format!("undone together with {name}\u{2019}s change"),
                None => "undone".to_owned(),
            },
            vec![Some(button("review.take-back", "Take back", off))],
        ),
        Some((PartState::Open, p)) if p.proof == ReviewProof::NoState => {
            (Sign::None, "no old text".to_owned(), vec![keep()])
        }
        Some((PartState::Open, p)) if p.no_take_back => (
            warns,
            rows::FOR_GOOD.to_owned(),
            vec![undo("Undo\u{2026}"), keep()],
        ),
        Some((PartState::Open, p)) if p.mixed && p.proof == ReviewProof::During => (
            warns,
            "not certain".to_owned(),
            vec![undo("Undo\u{2026}"), keep()],
        ),
        Some((PartState::Open, p)) if p.mixed => (
            warns,
            "same lines changed later".to_owned(),
            vec![undo("Undo both\u{2026}"), keep()],
        ),
        Some((PartState::Open, p)) if p.proof == ReviewProof::OnlyStep => {
            (warns, "not certain".to_owned(), vec![undo("Undo"), keep()])
        }
        Some((PartState::Open, _)) => (Sign::None, String::new(), vec![undo("Undo"), keep()]),
    };
    LineLook::Part {
        words: name_of(change, part, text.kind),
        sign,
        note,
        buttons: buttons.into_iter().flatten().collect(),
        on: shows.on == Some(change),
        below,
    }
}

/// What a change is called.
pub(super) fn name_of(change: Change, part: Option<&ReviewPart>, kind: FileKind) -> String {
    match (change, part, kind) {
        (Change::Name, ..) => "Name".to_owned(),
        (_, Some(part), _) if part.mode.is_some() => "Permissions".to_owned(),
        (_, _, FileKind::Binary) => "The whole file".to_owned(),
        (_, _, FileKind::Link) => "Link".to_owned(),
        (_, Some(part), _) => match rows::first_line(part) {
            Some(line) => format!("Line {line}"),
            None => "Permissions".to_owned(),
        },
        (_, None, _) => String::new(),
    }
}

fn part_lines(part: &ReviewPart, kind: FileKind, shows: &Shows) -> Vec<Row> {
    // the lines of an undone part are the file's own again, and a binary file has none
    if matches!(part.state, PartState::Undone { .. }) {
        return Vec::new();
    }
    if let Some(mode) = part.mode {
        return vec![
            line(None, Side::Gone, &rows::permissions(mode.old), shows.tab),
            line(None, Side::New, &rows::permissions(mode.new), shows.tab),
        ];
    }
    if kind == FileKind::Binary {
        return Vec::new();
    }
    let first = part.now.start + 1;
    let mut out = Vec::new();
    if let Some(after) = part.after.as_ref().filter(|_| part.mixed) {
        let by = match rows::later(part, shows.session) {
            Some(ReviewWriter::You) => "you".to_owned(),
            Some(ReviewWriter::Agent { name, .. }) => name,
            Some(ReviewWriter::Outside) => "another program".to_owned(),
            None => shows.name.to_owned(),
        };
        out.push(words(format!("Before {}", shows.name)));
        out.extend(lines(&part.old, None, Side::Gone, shows.tab));
        out.push(words(shows.name.to_owned()));
        out.extend(lines(after, None, Side::Same, shows.tab));
        out.push(words(format!("In the file now, by {by}")));
        out.extend(lines(&part.text, Some(first), Side::New, shows.tab));
        return out;
    }
    // a link only has its two values, and those have no number
    let numbers = kind != FileKind::Link;
    let number = |n: u32| numbers.then_some(n);
    let top = first.saturating_sub(part.before.len() as u32).max(1);
    out.extend(lines(&part.before, number(top), Side::Same, shows.tab));
    out.extend(lines(&part.old, None, Side::Gone, shows.tab));
    out.extend(lines(&part.text, number(first), Side::New, shows.tab));
    let after = first + part.text.len() as u32;
    out.extend(lines(&part.behind, number(after), Side::Same, shows.tab));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use runstav::methods::review::{LineRange, Marks};

    fn owned(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|l| format!("{l}\n")).collect()
    }

    fn part() -> ReviewPart {
        ReviewPart {
            now: LineRange { start: 5, end: 7 },
            mode: None,
            text: owned(&["new one", "new two"]),
            before: owned(&["over"]),
            behind: owned(&["under", "last"]),
            old: owned(&["old"]),
            after: None,
            writers: vec![ReviewWriter::Agent {
                session: "s".to_owned(),
                name: "Claude".to_owned(),
            }],
            proof: ReviewProof::Recorded,
            state: PartState::Open,
            mixed: false,
            others: Vec::new(),
            also: Vec::new(),
            no_take_back: false,
        }
    }

    fn text(parts: Vec<ReviewPart>) -> ReviewText {
        ReviewText {
            path: "src/a.rs".to_owned(),
            name: None,
            kind: FileKind::Edited,
            hash: Some("h".to_owned()),
            version: 1,
            parts,
            later: None,
            no_undo: None,
        }
    }

    fn shows(all: bool) -> Shows<'static> {
        Shows {
            session: "s",
            name: "Claude",
            on: None,
            all,
            name_open: true,
            off: false,
            tab: 4,
        }
    }

    /// The rows as words: the number, the sign, the text.
    fn said(rows: &[Row]) -> Vec<String> {
        let row = |(look, _): &Row| match look {
            LineLook::Blank => String::new(),
            LineLook::Words(w) => format!("= {w}"),
            LineLook::Part {
                words,
                note,
                buttons,
                ..
            } => {
                let buttons: Vec<&str> = buttons.iter().map(|b| b.words.as_str()).collect();
                format!("# {words} | {note} | {}", buttons.join(", "))
            }
            LineLook::Line { number, side, text } => {
                let sign = match side {
                    Side::Same => ' ',
                    Side::Gone => '-',
                    Side::New => '+',
                };
                let number = number.map(|n| n.to_string()).unwrap_or_default();
                format!("{number}{sign}{text}")
            }
        };
        rows.iter().map(row).collect()
    }

    #[test]
    fn a_card_shows_the_lines_that_go_and_the_lines_that_come() {
        let file = CardFile {
            path: "src/a.rs".to_owned(),
            name: None,
            kind: FileKind::Edited,
            marks: Marks::default(),
            hash: Some("h".to_owned()),
            parts: vec![part()],
            selected: true,
            no_undo: None,
            later: None,
            kept: 0,
            unsaved: false,
        };
        assert_eq!(
            said(&of_card(&file, 4)),
            [
                "= @@ 5 \u{b7} the file now \u{2192} after the undo",
                "5 over",
                "6-new one",
                "7-new two",
                "6+old",
                "7 under",
                "8 last",
            ]
        );
    }

    #[test]
    fn permissions_are_a_change_with_no_line() {
        let mut p = part();
        p.now = LineRange {
            start: u32::MAX,
            end: u32::MAX,
        };
        (p.text, p.old, p.before, p.behind) = Default::default();
        p.mode = Some(runstav::methods::review::ModeChange {
            old: 0o644,
            new: 0o755,
        });
        assert_eq!(
            said(&of_review(&text(vec![p]), &shows(false))),
            ["# Permissions |  | Undo, Keep", "-644", "+755"]
        );
    }

    #[test]
    fn a_review_has_the_numbers_of_the_file_now() {
        assert_eq!(
            said(&of_review(&text(vec![part()]), &shows(false))),
            [
                "# Line 6 |  | Undo, Keep",
                "5 over",
                "-old",
                "6+new one",
                "7+new two",
                "8 under",
                "9 last",
            ]
        );
    }

    #[test]
    fn the_same_lines_changed_later_show_three_texts() {
        let mut mixed = part();
        (mixed.mixed, mixed.after) = (true, Some(owned(&["his"])));
        mixed.writers.push(ReviewWriter::You);
        assert_eq!(
            said(&of_review(&text(vec![mixed]), &shows(false))),
            [
                "# Line 6 | same lines changed later | Undo both\u{2026}, Keep",
                "= Before Claude",
                "-old",
                "= Claude",
                " his",
                "= In the file now, by you",
                "6+new one",
                "7+new two",
            ]
        );
    }

    #[test]
    fn a_kept_part_shows_only_with_all_and_an_undone_one_has_no_lines() {
        let (mut kept, mut undone) = (part(), part());
        kept.state = PartState::Kept { keep: 1 };
        undone.state = PartState::Undone {
            operation: 2,
            together: None,
        };
        let text = text(vec![kept, undone]);
        assert_eq!(
            said(&of_review(&text, &shows(false))),
            ["# Line 6 | undone | Take back"]
        );
        let all = said(&of_review(&text, &shows(true)));
        assert_eq!(all[0], "# Line 6 | kept | Not reviewed");
        assert_eq!(all.len(), 8);
    }

    #[test]
    fn a_change_that_can_be_of_another_agent_asks_and_one_with_no_old_text_can_be_kept() {
        let (mut two, mut none) = (part(), part());
        (two.proof, two.mixed) = (ReviewProof::During, true);
        none.proof = ReviewProof::NoState;
        let rows = said(&of_review(&text(vec![two, none]), &shows(false)));
        assert_eq!(rows[0], "# Line 6 | not certain | Undo\u{2026}, Keep");
        assert!(rows.contains(&"# Line 6 | no old text | Keep".to_owned()));
    }

    #[test]
    fn a_change_says_before_the_click_that_its_undo_cannot_be_taken_back() {
        let mut p = part();
        p.no_take_back = true;
        let rows = said(&of_review(&text(vec![p]), &shows(false)));
        assert_eq!(
            rows[0],
            "# Line 6 | cannot be taken back | Undo\u{2026}, Keep"
        );
    }
}
