//! The lists of files of a review and of an undo card, and what they say of a file. Pure: the hub's answer goes in, and the
//! rows that [`super::page`] draws come out. No word here says more than the hub said.

use runstav::methods::review::{
    CardFile, FileKind, NoCopyReason, NoUndo, ReviewPart, ReviewProof, ReviewRow, ReviewWriter,
};

use super::page::{End, FileLook, FileRow, Reason, RowLook, Runs, Sign, Tick, Tone};
use crate::models::Keep;
use mynd::Ink;

/// The groups of a list, and what is said over each.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum Group {
    NotUndone,
    Changed,
    First,
    Comes,
    Back,
    NotYet,
    Cannot,
    NotReviewed,
    Reviewed,
    NotShown,
    NotBack,
}

impl Group {
    /// Each group with its number in what is kept of a tab: a new one comes last.
    const ALL: [Group; 11] = [
        Group::NotUndone,
        Group::Changed,
        Group::First,
        Group::Comes,
        Group::Back,
        Group::NotYet,
        Group::Cannot,
        Group::NotReviewed,
        Group::Reviewed,
        Group::NotShown,
        Group::NotBack,
    ];

    pub fn number(self) -> u8 {
        self as u8
    }

    pub fn of(number: u8) -> Option<Group> {
        Group::ALL.get(usize::from(number)).copied()
    }

    fn words(self) -> &'static str {
        match self {
            Group::NotUndone => "Not undone",
            Group::Changed => "Changed after you opened this card",
            Group::First => "Look at these first",
            Group::Comes => "The old text comes back",
            Group::Back => "The old text is back",
            Group::NotYet => "Not done yet",
            Group::Cannot => "Cannot be undone here",
            Group::NotReviewed => "Not reviewed",
            Group::Reviewed => "Reviewed",
            Group::NotShown => "Not shown",
            Group::NotBack => "Not put back",
        }
    }
}

/// What is selected in a list.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum Pick {
    Group(Group),
    /// The file with this path; one with no name has its place in the list after a `\0`.
    File(String),
    /// What drgnx cannot see, under the files.
    Note,
}

/// A file of a list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Item {
    /// Relative to the checkout; [`no_name`] for a file that came without its name.
    pub path: String,
    pub group: Group,
    pub tick: Tick,
    pub end: End,
    pub off: bool,
}

/// The name of PATH, and its folder.
pub(super) fn split(path: &str) -> (String, String) {
    match path.rsplit_once('/') {
        Some((folder, name)) => (name.to_owned(), folder.to_owned()),
        None => (path.to_owned(), String::new()),
    }
}

/// The path of the file number AT of a run that has no name now.
pub(super) fn no_name(at: usize) -> String {
    format!("\0{at}")
}

pub(super) fn icon_of(path: &str) -> &'static str {
    match crate::explorer::file_icon(path) {
        "file" => "file-text",
        icon => icon,
    }
}

fn file_look(item: &Item) -> FileLook {
    let private = item.path.starts_with('\0');
    let (name, folder) = if private {
        ("private file".to_owned(), String::new())
    } else {
        split(&item.path)
    };
    FileLook {
        icon: if private {
            "file-text"
        } else {
            icon_of(&item.path)
        },
        name,
        folder,
        tick: item.tick,
        end: item.end.clone(),
        off: item.off,
    }
}

fn says(f: &FileLook) -> String {
    let mut out = f.name.clone();
    for more in [&f.folder, &f.end.words] {
        if !more.is_empty() {
            out.push_str(", ");
            out.push_str(more);
        }
    }
    if let Some((plus, minus)) = f.end.lines {
        out.push_str(&format!(", {plus} lines added, {minus} removed"));
    }
    out.push_str(match f.tick {
        Tick::On => ". Selected.",
        Tick::Off => ". Not selected.",
        Tick::No | Tick::Room | Tick::Dash | Tick::Part => ".",
    });
    out
}

/// The rows of ITEMS under the headings of their groups, which stand together. OPEN says which groups show their files.
/// BOXES: the headings have a box over the boxes of their files.
pub(super) fn listed(
    items: &[Item],
    boxes: bool,
    open: impl Fn(Group) -> bool,
) -> Vec<(Pick, FileRow)> {
    let mut out: Vec<(Pick, FileRow)> = Vec::new();
    for of in items.chunk_by(|a, b| a.group == b.group) {
        let Some(group) = of.first().map(|i| i.group) else {
            continue;
        };
        let (shows, words) = (open(group), group.words());
        let tick = if boxes { together(of) } else { Tick::No };
        let look = RowLook::Group {
            words,
            count: of.len(),
            open: shows,
            tick,
            below: !out.is_empty(),
        };
        let state = if shows { "open" } else { "closed" };
        let row = FileRow {
            look: Keep(look),
            says: format!(
                "{words}, {}, {state}",
                crate::parts::plural(of.len(), "file")
            ),
        };
        out.push((Pick::Group(group), row));
        if !shows {
            continue;
        }
        out.extend(of.iter().map(|item| {
            let look = file_look(item);
            let row = FileRow {
                says: says(&look),
                look: Keep(RowLook::File(look)),
            };
            (Pick::File(item.path.clone()), row)
        }));
    }
    out
}

/// The box over the boxes of ITEMS; none when none of them has one.
fn together(items: &[Item]) -> Tick {
    let on = items.iter().filter(|i| i.tick == Tick::On).count();
    let off = items.iter().filter(|i| i.tick == Tick::Off).count();
    match (on, off) {
        (0, 0) => Tick::No,
        (0, _) => Tick::Off,
        (_, 0) => Tick::On,
        _ => Tick::Part,
    }
}

/// The words at the end of a row, with no picture.
pub(super) fn plain(words: &str) -> End {
    End {
        words: words.to_owned(),
        ..End::default()
    }
}

fn signed(icon: &'static str, tone: Tone, words: &str) -> End {
    End {
        sign: Sign::Icon(icon, tone),
        words: words.to_owned(),
        lines: None,
    }
}

const WARNS: Sign = Sign::Icon("triangle-alert", Tone::Warn);
const ASKS: Sign = Sign::Icon("circle-help", Tone::Warn);

/// Whether nobody knows which agent made one of PARTS.
fn during(parts: &[ReviewPart]) -> bool {
    parts.iter().any(|p| p.proof == ReviewProof::During)
}

/// Why nothing can be undone here, at the end of a row.
pub(super) fn cannot(no: &NoUndo) -> End {
    match no {
        NoUndo::Private => plain("private file"),
        NoUndo::NoCopy { reason } => plain(match reason {
            NoCopyReason::SecretFile => "secret file",
            NoCopyReason::IgnoreRule => "git ignores this file",
            NoCopyReason::OtherRepository => "in another repository",
            NoCopyReason::OutsideFolder => "outside this folder",
        }),
        NoUndo::SecretText => plain("password or key inside"),
        NoUndo::NotKept => plain("its text was not kept"),
        NoUndo::NoState => plain("no old text"),
        // the name of the branch is with the text: a long one would leave no room for the name of the file
        NoUndo::OtherBranch { .. } => plain("on another branch"),
        NoUndo::PlaceTaken => plain("its old place is taken"),
        NoUndo::NoPermission => signed("triangle-alert", Tone::Warn, "no permission to write"),
        NoUndo::OpenForWriting => signed("lock", Tone::Warn, "open in another program"),
        NoUndo::Changed | NoUndo::NewWriter => {
            signed("triangle-alert", Tone::Warn, "changed just now")
        }
        NoUndo::StepRuns => signed("triangle-alert", Tone::Warn, "a step runs"),
        NoUndo::Io { .. } => signed("triangle-alert", Tone::Warn, "disk error"),
        NoUndo::DeletedLater { by } => plain(&deleted_later(by)),
    }
}

/// What a row says of a file that another writer deleted after the agent.
fn deleted_later(by: &ReviewWriter) -> String {
    match by {
        ReviewWriter::Outside => "deleted later".to_owned(),
        w => format!("{} deleted this file later", writer(w)),
    }
}

/// The line for the N files that changed with no step that names them; none when there are none.
pub(super) fn unnamed(n: u32) -> Option<String> {
    let files = match n {
        0 => return None,
        1 => "1 more file".to_owned(),
        n => format!("{n} more files"),
    };
    Some(format!(
        "{files} changed in this time, and drgnx does not know by whom."
    ))
}

/// Over the text of a file that somebody changed later, on other lines than the agent's: an undo leaves them.
pub(super) fn later_reason(by: &ReviewWriter) -> Reason {
    let (lead, rest) = match by {
        ReviewWriter::You => (
            "You changed this file later.".to_owned(),
            "An undo here does not touch your lines.",
        ),
        ReviewWriter::Agent { name, .. } => (
            format!("{name} changed this file later."),
            "An undo here does not touch those lines.",
        ),
        ReviewWriter::Outside => (
            "This file was changed later.".to_owned(),
            "An undo here does not touch those lines.",
        ),
    };
    reason(Sign::Icon("info", Tone::Info), &lead, rest)
}

/// Whether nobody can take back an undo of one of PARTS: the lines there now look like a password or a key.
pub(super) fn for_good<'a>(parts: impl IntoIterator<Item = &'a ReviewPart>) -> bool {
    parts.into_iter().any(|p| p.no_take_back)
}

/// The words of a change whose undo nobody can take back, at its heading or at the row of its file.
pub(super) const FOR_GOOD: &str = "cannot be taken back";

/// What the row of FILE of a card says. UNSAVED: a window has text of it that is not saved.
pub(super) fn mark(file: &CardFile, unsaved: bool) -> End {
    if let Some(no) = &file.no_undo {
        return cannot(no);
    }
    if for_good(&file.parts) {
        return signed("triangle-alert", Tone::Warn, FOR_GOOD);
    }
    if file.marks.mixed && !during(&file.parts) {
        return signed("triangle-alert", Tone::Warn, "same lines changed later");
    }
    if unsaved {
        return End {
            sign: Sign::Dot,
            ..plain("you have unsaved text")
        };
    }
    if file.marks.not_certain || during(&file.parts) {
        return signed("circle-help", Tone::Warn, "not certain");
    }
    if file.later.is_some() {
        return plain("later changes stay");
    }
    if file.kept > 0 {
        return plain(&stays(file.kept));
    }
    match file.kind {
        FileKind::New => plain("new file, goes away"),
        FileKind::Deleted => plain("deleted file, comes back"),
        _ => End::default(),
    }
}

fn stays(kept: u32) -> String {
    match kept {
        1 => "1 kept change stays".to_owned(),
        n => format!("{n} kept changes stay"),
    }
}

/// Whether the user has to look at FILE of a card before it is undone.
pub(super) fn looks_first(file: &CardFile, unsaved: bool) -> bool {
    file.marks.mixed || file.marks.not_certain || unsaved || for_good(&file.parts)
}

/// The lines that come back and those that go, when FILE is undone.
pub(super) fn lines_of(file: &CardFile) -> Option<(u32, u32)> {
    let sum = |f: fn(&ReviewPart) -> usize| file.parts.iter().map(f).sum::<usize>() as u32;
    let shown = !file.parts.is_empty() && !matches!(file.kind, FileKind::Binary | FileKind::Mode);
    shown.then(|| (sum(|p| p.old.len()), sum(|p| p.text.len())))
}

/// Which group of a review the file ROW is in.
pub(super) fn group_of(row: &ReviewRow) -> Group {
    if row.kind == FileKind::Private || row.no_undo == Some(NoUndo::Private) {
        Group::NotShown
    } else if row.open == 0 {
        Group::Reviewed
    } else if row.marks.mixed || row.marks.not_certain || row.marks.no_old_text {
        Group::First
    } else {
        Group::NotReviewed
    }
}

/// What the row of a review says at its end.
pub(super) fn review_end(row: &ReviewRow) -> End {
    if group_of(row) == Group::NotShown {
        return plain("private file");
    }
    if let Some(NoUndo::DeletedLater { by }) = &row.no_undo {
        return plain(&deleted_later(by));
    }
    if row.open > 0 {
        if row.no_take_back {
            return signed("triangle-alert", Tone::Warn, FOR_GOOD);
        }
        if row.marks.mixed && !row.marks.not_certain {
            return signed("triangle-alert", Tone::Warn, "same lines changed later");
        }
        if row.marks.not_certain {
            return signed("circle-help", Tone::Warn, "not certain");
        }
        if row.marks.no_old_text {
            return plain("no old text");
        }
    } else if row.undone > 0 && row.kept == 0 {
        return signed("circle-check", Tone::Ok, "undone");
    }
    let words = match row.kind {
        FileKind::Binary => return plain("binary"),
        FileKind::New => "new file",
        FileKind::Deleted => "deleted file",
        FileKind::Renamed => "renamed",
        FileKind::Mode => return plain("permissions"),
        FileKind::Link => "link",
        FileKind::Edited | FileKind::Private => "",
    };
    End {
        lines: Some((row.plus, row.minus)),
        ..plain(words)
    }
}

fn strong(words: &str) -> (Ink, String) {
    (Ink::Strong, words.to_owned())
}

/// LEAD and then the words REST.
pub(super) fn told(lead: &str, rest: &str) -> Runs {
    let mut out = vec![strong(lead)];
    if !rest.is_empty() {
        out.push((Ink::Plain, format!(" {rest}")));
    }
    out
}

fn reason(sign: Sign, lead: &str, rest: &str) -> Reason {
    Reason {
        sign,
        words: told(lead, rest),
        button: None,
    }
}

/// The name of the writer W, for a sentence.
pub(super) fn writer(w: &ReviewWriter) -> String {
    match w {
        ReviewWriter::You => "You".to_owned(),
        ReviewWriter::Agent { name, .. } => name.clone(),
        ReviewWriter::Outside => "Another program".to_owned(),
    }
}

/// Why nothing can be undone here, over the text of the file; NAME is the agent, and ON the branch of now.
pub(super) fn cannot_reason(no: &NoUndo, name: &str, on: Option<&str>) -> Option<Reason> {
    let info = Sign::Icon("info", Tone::Info);
    Some(match no {
        NoUndo::SecretText => reason(
            WARNS,
            "This text has a password or key inside.",
            "drgnx does not keep a copy of such a text, so it does not undo this change. Change the file yourself.",
        ),
        NoUndo::NotKept => reason(
            WARNS,
            "This undo cannot be taken back.",
            "The text that went looked like a password or key, and drgnx keeps no copy of such a text.",
        ),
        NoUndo::OtherBranch { branch } => reason(
            info,
            &format!("{name} changed this file on another branch."),
            &format!(
                "The branch is {branch}. {}Go to that branch to undo this file. The card then changes by itself.",
                on.map(|b| format!("You are on {b} now. "))
                    .unwrap_or_default()
            ),
        ),
        NoUndo::OpenForWriting => reason(
            Sign::Icon("lock", Tone::Plain),
            "Another program has this file open for writing.",
            "The undo did not change the file. drgnx does not know which program it is. Close the file there, or wait until the program ends. Then press \u{201c}Try again\u{201d}.",
        ),
        NoUndo::Io { text } => reason(
            WARNS,
            "The disk gave an error.",
            &format!(
                "The undo did not change this file. The system says: \u{201c}{}\u{201d}. Other files on this disk can have errors too.",
                text.trim_end_matches('.')
            ),
        ),
        NoUndo::Changed | NoUndo::NewWriter => changed_reason(),
        NoUndo::StepRuns => reason(
            WARNS,
            "An agent\u{2019}s step still runs.",
            "This file has newer text that drgnx has not recorded yet. Undo works when that step ends.",
        ),
        NoUndo::NoPermission => reason(
            WARNS,
            "You have no permission to write this file.",
            "The undo did not change it.",
        ),
        NoUndo::PlaceTaken => reason(
            info,
            "Its old place is taken.",
            "Another file has that name now. The undo does not touch it.",
        ),
        // the hub records no old text only when it could not read the project before the step
        NoUndo::NoState => reason(
            info,
            "There is no old text: the project was not read in time.",
            "You can keep this change, but not undo it.",
        ),
        NoUndo::DeletedLater { by } => reason(
            info,
            &match by {
                ReviewWriter::Outside => "This file was deleted later.".to_owned(),
                w => format!("{} deleted this file later.", writer(w)),
            },
            "An undo does not bring it back. History does.",
        ),
        NoUndo::Private | NoUndo::NoCopy { .. } => reason(
            info,
            "drgnx keeps no copy of this file.",
            "So it cannot bring its old text back.",
        ),
    })
}

/// The file changed after the card opened.
pub(super) fn changed_reason() -> Reason {
    reason(
        WARNS,
        "This file changed after you opened the card.",
        "The undo left it as it is. Here you see its new text.",
    )
}

/// The first of PARTS whose undo nobody can take back.
pub(super) fn for_good_reason<'a>(
    parts: impl IntoIterator<Item = &'a ReviewPart>,
) -> Option<Reason> {
    let part = parts.into_iter().find(|p| p.no_take_back)?;
    Some(reason(
        WARNS,
        &format!("You cannot take back an undo of {}.", place(part).0),
        "The text there now looks like a password or key, and drgnx does not keep such a text.",
    ))
}

/// The first line that PART is about, as a user counts; none: it is the permissions of the file.
pub(super) fn first_line(part: &ReviewPart) -> Option<u32> {
    part.mode.is_none().then(|| part.now.start + 1)
}

/// What PART is about, for the middle of a sentence, and the "was" that goes with it.
pub(super) fn place(part: &ReviewPart) -> (String, &'static str) {
    match first_line(part) {
        Some(line) => (format!("line {line}"), "was"),
        None => ("the permissions".to_owned(), "were"),
    }
}

/// WORDS as the start of a sentence.
pub(super) fn starts(words: &str) -> String {
    let mut chars = words.chars();
    let first = chars.next().into_iter().flat_map(char::to_uppercase);
    first.chain(chars.clone()).collect()
}

/// The permissions MODE as a user writes them: `755`.
pub(super) fn permissions(mode: u32) -> String {
    format!("{:03o}", mode & 0o7777)
}

/// Who changed PART after the agent, for a sentence: `You`, `Codex`.
pub(super) fn later(part: &ReviewPart, session: &str) -> Option<ReviewWriter> {
    let not_mine = |w: &&ReviewWriter| match w {
        ReviewWriter::Agent { session: s, .. } => s != session,
        ReviewWriter::You | ReviewWriter::Outside => true,
    };
    let writers = part.writers.iter().rev().find(not_mine);
    writers.or_else(|| part.others.first()).cloned()
}

/// What a card says over the text of FILE, before anything is undone. SESSION is the agent's, and NAME its name.
pub(super) fn card_reasons(
    file: &CardFile,
    unsaved: bool,
    session: &str,
    name: &str,
) -> Vec<Reason> {
    let mut out = Vec::new();
    let clash = file
        .parts
        .iter()
        .find(|p| p.mixed && p.proof != ReviewProof::During);
    if let Some(part) = clash {
        let (place, was) = place(part);
        let place = starts(&place);
        let lead = match later(part, session) {
            Some(_) => format!("{place} {was} changed again after {name}."),
            None => format!("{place} {was} changed again by a later turn of {name}."),
        };
        out.push(reason(
            WARNS,
            &lead,
            "If you undo this file, the later change goes too. It stays in Kept texts.",
        ));
    }
    if let Some(later) = file.later.as_ref().filter(|_| clash.is_none()) {
        out.push(reason(
            Sign::Icon("info", Tone::Info),
            "Later changes stay.",
            &format!(
                "Line {} was changed after {name}. The undo does not touch it.",
                later.line
            ),
        ));
    }
    out.extend(for_good_reason(&file.parts));
    if unsaved {
        out.push(reason(
            Sign::Dot,
            "You have unsaved text in this file.",
            &format!("Your lines stay, not saved. {name}\u{2019}s lines go from your window too."),
        ));
    }
    if let Some(r) = not_certain(&file.parts, file.marks.not_certain, session, name) {
        out.push(r);
    }
    if file.kept > 0 {
        let sign = Sign::Icon("info", Tone::Info);
        out.push(reason(
            sign,
            &format!("{}.", stays(file.kept)),
            if file.kept == 1 {
                "The undo does not touch it."
            } else {
                "The undo does not touch them."
            },
        ));
    }
    out
}

/// Nobody saw who wrote one of PARTS.
pub(super) fn not_certain(
    parts: &[ReviewPart],
    marked: bool,
    session: &str,
    name: &str,
) -> Option<Reason> {
    let lead = format!("Not certain that {name} did this.");
    let of = parts.iter().find(|p| p.proof == ReviewProof::During);
    if let Some(part) = of {
        let rest = match other(part, session) {
            Some(ReviewWriter::Agent { name: who, .. }) => {
                format!("{who} worked at the same time. This may be the work of {who}.")
            }
            Some(ReviewWriter::You) => {
                "You changed this file at the same time. This may be your work.".to_owned()
            }
            Some(ReviewWriter::Outside) => {
                "Another program changed this file at the same time.".to_owned()
            }
            None => "Another agent worked at the same time.".to_owned(),
        };
        return Some(reason(ASKS, &lead, &rest));
    }
    let only = parts.iter().any(|p| p.proof == ReviewProof::OnlyStep);
    (only || marked).then(|| {
        reason(
            ASKS,
            &lead,
            "The file changed while its shell command ran. No other agent worked at that time.",
        )
    })
}

/// Who else can have made PART: another agent first, else the user or another program.
pub(super) fn other(part: &ReviewPart, session: &str) -> Option<ReviewWriter> {
    let agent =
        |w: &&ReviewWriter| matches!(w, ReviewWriter::Agent { session: s, .. } if s != session);
    let mut all = part.others.iter().chain(&part.writers);
    let not_agent = |w: &&ReviewWriter| !matches!(w, ReviewWriter::Agent { .. });
    let rest = || part.others.iter().find(not_agent);
    all.find(agent).or_else(rest).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use runstav::methods::review::{LineRange, Marks, PartState};

    fn part(proof: ReviewProof, mixed: bool) -> ReviewPart {
        ReviewPart {
            now: LineRange { start: 5, end: 6 },
            mode: None,
            text: vec!["now\n".to_owned()],
            before: Vec::new(),
            behind: Vec::new(),
            old: vec!["a\n".to_owned(), "b\n".to_owned()],
            after: None,
            writers: vec![
                ReviewWriter::Agent {
                    session: "s".to_owned(),
                    name: "Claude".to_owned(),
                },
                ReviewWriter::You,
            ],
            proof,
            state: PartState::Open,
            mixed,
            others: Vec::new(),
            also: Vec::new(),
            no_take_back: false,
        }
    }

    fn file(path: &str, parts: Vec<ReviewPart>) -> CardFile {
        CardFile {
            path: path.to_owned(),
            name: None,
            kind: FileKind::Edited,
            marks: Marks {
                mixed: parts.iter().any(|p| p.mixed),
                not_certain: false,
                no_old_text: false,
            },
            hash: Some("h".to_owned()),
            selected: true,
            parts,
            no_undo: None,
            later: None,
            kept: 0,
            unsaved: false,
        }
    }

    fn item(path: &str, group: Group, tick: Tick) -> Item {
        Item {
            path: path.to_owned(),
            group,
            tick,
            end: End::default(),
            off: false,
        }
    }

    #[test]
    fn the_first_reason_that_counts_is_the_mark_of_a_file() {
        let mut f = file("src/a.rs", vec![part(ReviewProof::Recorded, true)]);
        assert_eq!(mark(&f, true).words, "same lines changed later");
        f.no_undo = Some(NoUndo::SecretText);
        assert_eq!(mark(&f, true).words, "password or key inside");
        let mut f = file("src/a.rs", vec![part(ReviewProof::During, true)]);
        assert_eq!(mark(&f, false).words, "not certain");
        assert_eq!(mark(&f, true).words, "you have unsaved text");
        f = file("src/a.rs", vec![part(ReviewProof::Recorded, false)]);
        assert_eq!(mark(&f, false), End::default());
        f.kind = FileKind::New;
        assert_eq!(mark(&f, false).words, "new file, goes away");
        assert!(!looks_first(&f, false));
        f.parts[0].no_take_back = true;
        assert_eq!(mark(&f, true).words, FOR_GOOD);
        assert!(looks_first(&f, false));
    }

    #[test]
    fn a_doubt_names_who_else_can_have_made_the_change() {
        let mut p = part(ReviewProof::During, true);
        p.writers.truncate(1);
        let mut says = |others: Vec<ReviewWriter>| {
            p.others = others;
            let r = not_certain(std::slice::from_ref(&p), false, "s", "Claude");
            r.expect("a doubt").words[1].1.trim().to_owned()
        };
        assert_eq!(
            says(vec![ReviewWriter::You]),
            "You changed this file at the same time. This may be your work."
        );
        assert_eq!(
            says(vec![ReviewWriter::Outside]),
            "Another program changed this file at the same time."
        );
        let codex = ReviewWriter::Agent {
            session: "x".to_owned(),
            name: "Codex".to_owned(),
        };
        assert_eq!(
            says(vec![ReviewWriter::You, codex]),
            "Codex worked at the same time. This may be the work of Codex."
        );
    }

    #[test]
    fn a_heading_has_a_box_over_the_boxes_of_its_files() {
        let items = [
            item("a", Group::First, Tick::On),
            item("b", Group::First, Tick::Off),
            item("c", Group::Comes, Tick::On),
            item("d", Group::Cannot, Tick::Dash),
        ];
        let rows = listed(&items, true, |g| g != Group::Comes);
        let looks: Vec<_> = rows
            .iter()
            .filter_map(|(_, r)| match &r.look.0 {
                RowLook::Group {
                    words, tick, open, ..
                } => Some((*words, *tick, *open)),
                _ => None,
            })
            .collect();
        assert_eq!(
            looks,
            [
                ("Look at these first", Tick::Part, true),
                ("The old text comes back", Tick::On, false),
                ("Cannot be undone here", Tick::No, true),
            ]
        );
        assert_eq!(rows.len(), 6, "a closed group shows no file");
    }

    #[test]
    fn a_file_with_no_name_says_only_that_it_is_private() {
        let rows = listed(&[item(&no_name(3), Group::Back, Tick::Room)], false, |_| {
            true
        });
        assert_eq!(rows[1].1.says, "private file.");
        assert_eq!(rows[1].0, Pick::File(no_name(3)));
    }

    #[test]
    fn a_later_change_of_the_same_agent_is_said_to_be_its_own() {
        let mut own = part(ReviewProof::Recorded, true);
        own.writers.truncate(1);
        let words = |f: &CardFile| card_reasons(f, false, "s", "Claude")[0].words[0].1.clone();
        assert_eq!(
            words(&file("a", vec![own])),
            "Line 6 was changed again by a later turn of Claude."
        );
        let yours = part(ReviewProof::Recorded, true);
        assert_eq!(
            words(&file("a", vec![yours])),
            "Line 6 was changed again after Claude."
        );
    }

    #[test]
    fn each_group_keeps_its_number() {
        for group in Group::ALL {
            assert_eq!(Group::of(group.number()), Some(group));
        }
    }
}
