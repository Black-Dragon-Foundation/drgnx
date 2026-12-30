//! The rows of the Clipboard view: what each says, their order, and the search. All of it is worked out from the pieces
//! and the deletions; nothing here is kept.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use saman::Cancel;
use skra::pieces::{How, Keep, Origin, Piece, PieceId, PieceState};
use skra::{DocId, EventId};

use super::owner::{NotKept, Pieces};

/// So many characters of a first line are shown.
const SHOWN: usize = 400;
/// So many characters of it are spoken.
const SPOKEN: usize = 80;

/// What a row is, whatever its place is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum RowId {
    /// The text on the clipboard that is not kept.
    NotKept,
    Piece(PieceId),
    Deletion(DocId, EventId),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Copied,
    Cut,
    /// The user deleted the text in a file.
    Deleted,
    /// The user deleted the piece in this view, which can bring it back.
    Gone,
    NotKept(NotKept),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum Filter {
    #[default]
    All,
    Copied,
    Deleted,
    Outside,
    Pinned,
}

impl Filter {
    pub const ALL: [Filter; 5] = [
        Filter::All,
        Filter::Copied,
        Filter::Deleted,
        Filter::Outside,
        Filter::Pinned,
    ];
    /// Those of the small list.
    pub const SMALL: [Filter; 3] = [Filter::All, Filter::Deleted, Filter::Pinned];
}

/// One row. It has no `Debug`: a text of the user must not get into a log.
#[derive(Clone)]
pub struct Row {
    pub id: RowId,
    pub kind: Kind,
    pub pinned: bool,
    pub time_ms: u64,
    pub text: Arc<str>,
    /// Counted once: a text can have many megabytes.
    lines: usize,
    pub name: Option<String>,
    /// None: only for the text that is not kept.
    pub origin: Option<Origin>,
    pub parts: Vec<u64>,
    /// It is not on the disk: why.
    pub memory: Option<Memory>,
    /// Why its last delete did not work.
    pub failed: Option<String>,
}

/// Why a piece is only in memory.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Memory {
    /// It is not known yet if its file is private.
    Asked,
    Ignored,
}

/// How many lines TEXT has. A line end at its end begins no other line.
fn count_lines(text: &str) -> usize {
    text.bytes().filter(|b| *b == b'\n').count() + usize::from(!text.ends_with('\n'))
}

impl Row {
    fn of(piece: &Piece, kind: Kind, pieces: &Pieces, known: &HashMap<RowId, &Row>) -> Row {
        let memory = match (piece.keep, pieces.asked(piece.id)) {
            (Keep::Disk, _) => None,
            (Keep::Memory, true) => Some(Memory::Asked),
            (Keep::Memory, false) => Some(Memory::Ignored),
        };
        let id = RowId::Piece(piece.id);
        let known = known.get(&id).filter(|r| Arc::ptr_eq(&r.text, &piece.text));
        Row {
            id,
            kind,
            pinned: piece.state == PieceState::Pinned,
            time_ms: piece.used.time_ms,
            text: Arc::clone(&piece.text),
            lines: known.map_or_else(|| count_lines(&piece.text), |r| r.lines),
            name: piece.name.clone(),
            origin: Some(piece.used.origin.clone()),
            parts: piece.used.parts.clone(),
            memory,
            failed: pieces.could_not_delete(piece.id).map(str::to_owned),
        }
    }

    /// The row of the deletion D in the text DOC, whose file is PATH in the folder PROJECT.
    pub fn deletion(doc: DocId, d: &skjal::Deletion<'_>, project: &Path, path: &Path) -> Row {
        let text: Arc<str> = d.parts.join("\n").into();
        let parts = match d.parts.as_slice() {
            [_] => Vec::new(),
            many => many.iter().map(|p| p.len() as u64).collect(),
        };
        Row {
            id: RowId::Deletion(doc, d.id),
            kind: Kind::Deleted,
            pinned: false,
            time_ms: d.time_ms,
            lines: count_lines(&text),
            text,
            name: None,
            origin: Some(Origin::File {
                project: project.to_path_buf(),
                path: path.to_path_buf(),
                line: d.line,
                step: Some(d.id),
            }),
            parts,
            memory: None,
            failed: None,
        }
    }

    /// The parts of its text, for a text of several cursors.
    pub fn part_texts(&self) -> Option<Vec<String>> {
        let mut at = 0;
        let mut out = Vec::with_capacity(self.parts.len());
        for n in &self.parts {
            let end = at + *n as usize;
            out.push(self.text.get(at..end)?.to_owned());
            at = end + 1;
        }
        (!out.is_empty()).then_some(out)
    }

    /// Whether the user can paste it, copy it and read it.
    pub fn has_text(&self) -> bool {
        !matches!(self.kind, Kind::NotKept(_) | Kind::Gone)
    }

    /// This row with TEXT in the place of its own; PARTS are the bytes that each cursor gets, when several get one.
    pub fn with_text(&self, text: impl Into<Arc<str>>, parts: Vec<u64>) -> Row {
        let text = text.into();
        Row {
            lines: count_lines(&text),
            text,
            parts,
            ..self.clone()
        }
    }

    fn is_outside(&self) -> bool {
        matches!(self.origin, Some(Origin::Outside { .. }))
    }

    /// Whether the user made it of another piece.
    fn is_edited(&self) -> bool {
        matches!(self.origin, Some(Origin::Edited { .. }))
    }

    fn in_filter(&self, filter: Filter) -> bool {
        match filter {
            Filter::All => true,
            Filter::Copied => !self.is_outside() && self.kind != Kind::Deleted,
            Filter::Deleted => self.kind == Kind::Deleted,
            Filter::Outside => self.is_outside(),
            Filter::Pinned => self.pinned,
        }
    }

    /// The project and the file it is from.
    pub fn place(&self) -> (Option<&Path>, Option<&Path>) {
        match &self.origin {
            Some(Origin::File { project, path, .. }) => (Some(project), Some(path)),
            Some(Origin::Terminal { project }) => (Some(project), None),
            _ => (None, None),
        }
    }

    /// How many lines it has: for a text with more than one.
    pub fn lines(&self) -> Option<usize> {
        (self.lines > 1 && self.has_text()).then_some(self.lines)
    }

    /// The line (from 1) that its first line had.
    pub fn first_line(&self) -> u64 {
        match &self.origin {
            Some(Origin::File { line, .. }) => line + 1,
            _ => 1,
        }
    }
}

/// The rows of the view with the number VIEW, the newest first: the pieces, those that this view deleted, and the DELETIONS
/// of files. The pinned ones are not apart yet ([`Question::pick`]). OLD are the rows before these: a text that is still
/// there is not read again.
pub fn gather(pieces: &Pieces, view: u64, deletions: Vec<Row>, old: &[Row]) -> Vec<Row> {
    let known: HashMap<RowId, &Row> = old.iter().map(|r| (r.id, r)).collect();
    let kind = |p: &Piece| match p.used.how {
        How::Cut | How::Killed => Kind::Cut,
        How::Copied | How::Pasted | How::Edited => Kind::Copied,
    };
    let kept = pieces.rows();
    let mut more: Vec<Row> = pieces
        .deleted_in(view)
        .map(|p| Row::of(p, Kind::Gone, pieces, &known))
        .chain(deletions)
        .collect();
    more.sort_by_key(|r| std::cmp::Reverse(r.time_ms));
    let mut more = more.into_iter().peekable();
    // a piece that was used just now is on top before its new time is there, so the time of a row is at least that of the
    // rows below it
    let mut times: Vec<u64> = kept.iter().map(|p| p.used.time_ms).collect();
    for i in (1..times.len()).rev() {
        times[i - 1] = times[i - 1].max(times[i]);
    }
    let mut out = Vec::with_capacity(kept.len() + 1);
    if let Some(why) = pieces.not_kept() {
        out.push(Row {
            id: RowId::NotKept,
            kind: Kind::NotKept(why),
            pinned: false,
            time_ms: 0,
            text: Arc::from(""),
            lines: 1,
            name: None,
            origin: None,
            parts: Vec::new(),
            memory: None,
            failed: None,
        });
    }
    for (piece, time_ms) in kept.into_iter().zip(times) {
        while let Some(row) = more.next_if(|r| r.time_ms > time_ms) {
            out.push(row);
        }
        let row = Row::of(piece, kind(piece), pieces, &known);
        out.push(Row { time_ms, ..row });
    }
    out.extend(more);
    out
}

/// What the user looks for.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Question {
    pub words: String,
    pub filter: Filter,
    /// The project, for `This project`.
    pub project: Option<PathBuf>,
    /// The pinned ones are not apart: the small list has the newest piece first, whatever it is.
    pub by_time: bool,
}

impl Question {
    /// The words to find in a text, and those that a file must have (`in:gateway.rs`), all in small letters.
    fn parse(&self) -> (Vec<String>, Vec<String>) {
        let low = self.words.to_lowercase();
        let (files, words): (Vec<&str>, Vec<&str>) =
            low.split_whitespace().partition(|w| w.starts_with("in:"));
        let files = files.iter().map(|w| w[3..].to_owned());
        (
            words.into_iter().map(str::to_owned).collect(),
            files.filter(|w| !w.is_empty()).collect(),
        )
    }

    /// The words that the found texts have.
    pub fn found_words(&self) -> Vec<String> {
        self.parse().0
    }

    /// Whether the search has a word; without one there is nothing to wait for.
    pub fn searches(&self) -> bool {
        let (words, files) = self.parse();
        !words.is_empty() || !files.is_empty()
    }

    /// The ROWS that the question has, in the order that the list shows: the pinned ones by name, then the others, or all
    /// by their time. None when CANCEL came.
    pub fn pick(&self, rows: &[Row], cancel: &Cancel) -> Option<Vec<Row>> {
        let (words, files) = self.parse();
        let search = !words.is_empty() || !files.is_empty();
        let mut out = Vec::new();
        for row in rows {
            if cancel.is_cancelled() {
                return None;
            }
            let here = match (&self.project, row.place().0) {
                (Some(p), Some(of)) => p == of,
                // the text on the clipboard now is everywhere
                (Some(_), None) => matches!(row.kind, Kind::NotKept(_)),
                (None, _) => true,
            };
            if here && row.in_filter(self.filter) && (!search || has(row, &words, &files)) {
                out.push(row.clone());
            }
        }
        if self.by_time && self.filter != Filter::Pinned {
            return Some(out);
        }
        // stable: the rest keep their order
        out.sort_by(|a, b| match (a.pinned, b.pinned) {
            (true, true) => a.name.cmp(&b.name),
            (x, y) => y.cmp(&x),
        });
        Some(out)
    }
}

fn has(row: &Row, words: &[String], files: &[String]) -> bool {
    if !row.has_text() {
        return false;
    }
    let (project, path) = row.place();
    let low = |p: Option<&Path>| p.map_or_else(String::new, |p| p.to_string_lossy().to_lowercase());
    let (project, path) = (low(project), low(path));
    let project = project.rsplit('/').next().unwrap_or_default();
    if !files.iter().all(|f| path.contains(f.as_str())) {
        return false;
    }
    let name = row.name.as_deref().unwrap_or_default().to_lowercase();
    let text = if words.is_empty() {
        String::new()
    } else {
        row.text.to_lowercase()
    };
    words.iter().all(|w| {
        let w = w.as_str();
        text.contains(w) || name.contains(w) || path.contains(w) || project.contains(w)
    })
}

/// The places of WORDS (in small letters) in TEXT, as bytes from and to, in order and apart; MOST of them at the most.
pub fn hits(text: &str, words: &[String], most: usize) -> Vec<(usize, usize)> {
    if words.is_empty() {
        return Vec::new();
    }
    // a small letter can have another length than the letter: where each byte of LOW is from
    let (low, from) = if text.is_ascii() {
        (text.to_ascii_lowercase(), None)
    } else {
        let mut low = String::with_capacity(text.len());
        let mut from = Vec::with_capacity(text.len() + 1);
        for (at, c) in text.char_indices() {
            low.extend(c.to_lowercase());
            from.resize(low.len(), (at, at + c.len_utf8()));
        }
        (low, Some(from))
    };
    let place = |a: usize, z: usize| match &from {
        None => (a, z),
        Some(from) => (from[a].0, from[z - 1].1),
    };
    let mut out: Vec<(usize, usize)> = words
        .iter()
        .flat_map(|w| low.match_indices(w.as_str()).take(most))
        .map(|(at, w)| place(at, at + w.len()))
        .collect();
    out.sort_unstable();
    out.dedup_by(|next, last| {
        let over = next.0 < last.1;
        if over {
            last.1 = last.1.max(next.1);
        }
        over
    });
    out.truncate(most);
    out
}

/// The first line of TEXT with a word, as a row shows it.
pub fn first(text: &str) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty());
    let Some(line) = line else {
        return "(blank)".to_owned();
    };
    let shown = line.trim().chars().take(SHOWN);
    shown
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// Where and when the words are for: the project of the window, and the day now.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Here {
    pub project: Option<PathBuf>,
    pub day: i64,
}

impl Here {
    /// The name of the project of ROW, when it is not the one of the window.
    fn other_project(&self, row: &Row) -> Option<String> {
        let of = row.place().0?;
        (Some(of) != self.project.as_deref()).then(|| file_name(of))
    }

    /// The word of the row's origin: `gateway.rs:120`, `notes-app · package.json:1`, `Firefox`.
    pub fn origin(&self, row: &Row) -> String {
        let what = match &row.origin {
            Some(Origin::File { path, line, .. }) => format!("{}:{}", file_name(path), line + 1),
            _ => plain_origin(row, "terminal"),
        };
        match self.other_project(row) {
            Some(project) => format!("{project} \u{b7} {what}"),
            None => what,
        }
    }

    /// Where the piece is from, and when: `Deleted from gateway.rs, line 120` and `· today 14:31`.
    pub fn from_line(&self, row: &Row) -> (String, String) {
        let verb = match row.kind {
            Kind::NotKept(_) => return (self.words(row), String::new()),
            Kind::Deleted => "Deleted",
            Kind::Cut => "Cut",
            Kind::Copied | Kind::Gone if row.is_edited() => "Edited",
            Kind::Copied | Kind::Gone => "Copied",
        };
        let what = match &row.origin {
            Some(Origin::File { path, line, .. }) => {
                format!("{}, line {}", file_name(path), line + 1)
            }
            _ => plain_origin(row, "the terminal"),
        };
        let project = self.other_project(row);
        let project = project.map_or_else(String::new, |p| format!(", in {p}"));
        let at = stund::local(row.time_ms / 1000);
        let day = match self.day - at.day {
            0 => "today".to_owned(),
            1 => "yesterday".to_owned(),
            _ => date(at.day, self.day),
        };
        let when = format!("\u{b7} {day} {}", time(row));
        (format!("{verb} from {what}{project}"), when)
    }

    /// The heading that the row is under.
    pub fn heading(&self, row: &Row) -> String {
        if row.pinned {
            return "Pinned".to_owned();
        }
        let day = self.day_of(row);
        if day.is_empty() {
            "Today".to_owned()
        } else {
            day
        }
    }

    /// The heading of the row in the small list, which has all rows in the order of their time: its day, and none for today.
    pub fn day_of(&self, row: &Row) -> String {
        // the text that is not kept is on the clipboard now
        if matches!(row.kind, Kind::NotKept(_)) {
            return String::new();
        }
        let day = stund::local(row.time_ms / 1000).day;
        match self.day - day {
            0 => String::new(),
            1 => "Yesterday".to_owned(),
            _ => date(day, self.day),
        }
    }

    /// What the row shows as its text.
    pub fn words(&self, row: &Row) -> String {
        match (row.kind, &row.name) {
            (Kind::NotKept(NotKept::Secret), _) => "Secret text \u{b7} not kept".to_owned(),
            (Kind::NotKept(NotKept::TooLarge { bytes }), _) => {
                format!("{} MB \u{b7} too large to keep", bytes.div_ceil(1 << 20))
            }
            (Kind::Gone, _) => "Deleted".to_owned(),
            (_, Some(name)) => name.clone(),
            (_, None) => first(&row.text),
        }
    }

    /// What a screen reader says for the row; it says the place in the list itself.
    pub fn says(&self, row: &Row) -> String {
        let kind = match row.kind {
            Kind::NotKept(NotKept::Secret) => return "Not kept, secret.".to_owned(),
            Kind::NotKept(NotKept::TooLarge { .. }) => {
                return format!("{}.", self.words(row).replace(" \u{b7}", ","));
            }
            Kind::Gone => return "Deleted. Enter brings it back.".to_owned(),
            Kind::Deleted => "Deleted",
            Kind::Cut => "Cut",
            Kind::Copied if row.is_edited() => "Edited",
            Kind::Copied => "Copied",
        };
        let lines = row.lines().map(|n| format!(", {n} lines"));
        let first: String = first(&row.text).chars().take(SPOKEN).collect();
        let from = match &row.origin {
            Some(Origin::File { path, line, .. }) => {
                format!("{}, line {}", file_name(path), line + 1)
            }
            _ => plain_origin(row, "the terminal"),
        };
        let project = self.other_project(row);
        let project = project.map_or_else(String::new, |p| format!(" in {p}"));
        let mut out = format!(
            "{kind} text{}: {first}. From {from}{project}, {}.",
            lines.unwrap_or_default(),
            time(row)
        );
        match &row.name {
            Some(name) if row.pinned => out.push_str(&format!(" Pinned, {name}.")),
            None if row.pinned => out.push_str(" Pinned."),
            _ => {}
        }
        if let Some(why) = note(row) {
            out.push_str(&format!(" {why}."));
        }
        out
    }
}

/// The word of an origin that is no file.
fn plain_origin(row: &Row, terminal: &str) -> String {
    match &row.origin {
        Some(Origin::Terminal { .. }) => terminal.to_owned(),
        Some(Origin::Outside { program: Some(p) }) => p.clone(),
        Some(Origin::Outside { program: None }) => "another program".to_owned(),
        Some(Origin::Agent { name }) => name.clone(),
        Some(Origin::Field) => "a text field".to_owned(),
        Some(Origin::Edited { .. }) => "another piece".to_owned(),
        Some(Origin::File { .. }) | None => String::new(),
    }
}

/// Why the row could not be deleted.
pub fn failed(row: &Row) -> Option<String> {
    let why = row.failed.as_ref()?;
    Some(format!("Could not delete: {why}"))
}

/// Why the row is not on the disk, or why it could not be deleted.
pub fn note(row: &Row) -> Option<String> {
    if let Some(failed) = failed(row) {
        return Some(failed);
    }
    let why = match row.memory? {
        Memory::Asked => "Not on the disk yet: drgnx does not know if this file is private",
        Memory::Ignored => "Not kept on the disk: git ignores this file",
    };
    Some(why.to_owned())
}

/// The time of the row, `14:31`; none for the text that is on the clipboard now.
pub fn time(row: &Row) -> String {
    if matches!(row.kind, Kind::NotKept(_)) {
        return String::new();
    }
    let minute = stund::local(row.time_ms / 1000).minute;
    format!("{:02}:{:02}", minute / 60, minute % 60)
}

/// The day DAY as `12 December`, with its year when TODAY is in another one.
pub(crate) fn date(day: i64, today: i64) -> String {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let (year, month, d) = stund::civil_from_days(day);
    let month = MONTHS[(month as usize - 1) % 12];
    if stund::civil_from_days(today).0 == year {
        format!("{d} {month}")
    } else {
        format!("{d} {month} {year}")
    }
}
