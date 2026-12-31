//! The work of a History view that waits for the disk or takes time, on a thread of its own: the changes of the file, the
//! rows of the list, and the picture of the selected row. A [`Want`] says all that the view asks; a part of the answer
//! before ([`Done`]) that was made for the same question is taken as it is.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use runstav::methods::files::Privacy;
use skjal::history::{Cannot, Change, Did, MarkKind, Picture, Row, TakeOut, Timeline, moved_along};
use skra::history::MASK;
use skra::places;
use skra::{DocId, EventId, Made, WriterId};
use vefr::Rope;

use super::source::Source;
use super::words::{self, Mode, Of, Who};
use crate::link::Link;
use crate::parts::plural;
use crate::strip::name_of;

/// So many rows of a project are kept, the newest ones, and so many characters of each to look through.
const PROJECT_ROWS: usize = 2000;
const PROJECT_TEXT: usize = 4000;
/// The characters of the name of a commit that a row shows.
const SHA: usize = 7;

/// What a row is of.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum What {
    /// The changes from this one on that a person reads as one.
    Run(EventId),
    /// One change of an open row.
    Step(EventId),
    /// A moment, by its time.
    Saved(u64),
    Branch(u64),
    Gap(u64),
    Tests(u64),
    Commit(String),
    /// The file is not there any more.
    Deleted,
}

/// Which row it is, also after the list was read again.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct RowId {
    pub path: PathBuf,
    pub what: What,
}

/// The text that the view is of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Text {
    /// An open file, at one version of its text, with the hash of what the disk has.
    File {
        path: PathBuf,
        doc: DocId,
        version: u64,
        disk: Option<[u8; 32]>,
    },
    /// The files under a folder, with the versions of the open ones.
    Project {
        root: PathBuf,
        open: BTreeMap<PathBuf, (DocId, u64)>,
    },
}

/// All that a view asks.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Want {
    pub text: Text,
    /// It goes up when a history was deleted: nothing of before is taken.
    pub again: u64,
    /// Only the changes of these chars of the text of now.
    pub part: Option<Range<usize>>,
    /// The rows whose single changes show.
    pub open: BTreeSet<RowId>,
    /// The text to look for.
    pub words: String,
    /// The number of what the hub said.
    pub hub: u64,
    /// The selected row; none: the newest change.
    pub picked: Option<RowId>,
    pub mode: Mode,
    /// For a place that waits: whether it takes the old text.
    pub choices: BTreeMap<usize, bool>,
    /// The most rows that a search shows (`history.found`).
    pub found: usize,
}

impl Want {
    /// The whole list of TEXT.
    pub fn of(text: Text) -> Want {
        Want {
            text,
            again: 0,
            part: None,
            open: BTreeSet::new(),
            words: String::new(),
            hub: 0,
            picked: None,
            mode: Mode::default(),
            choices: BTreeMap::new(),
            found: usize::MAX,
        }
    }

    fn same_text(&self, other: &Want) -> bool {
        self.text == other.text && self.again == other.again
    }

    fn same_rows(&self, other: &Want) -> bool {
        self.same_text(other)
            && self.part == other.part
            && self.open == other.open
            && self.words == other.words
            && self.hub == other.hub
    }
}

impl RowId {
    /// The row as it is kept for a window with the project ROOT.
    pub fn kept(&self, root: Option<&Path>) -> places::Step {
        places::Step {
            file: places::Path::of(&self.path, root),
            what: match &self.what {
                What::Run(id) => places::What::Run(*id),
                What::Step(id) => places::What::Step(*id),
                What::Saved(ms) => places::What::Saved(*ms),
                What::Branch(ms) => places::What::Branch(*ms),
                What::Gap(ms) => places::What::Gap(*ms),
                What::Tests(ms) => places::What::Tests(*ms),
                What::Commit(id) => places::What::Commit(id.clone()),
                What::Deleted => places::What::Deleted,
            },
        }
    }

    /// The row of STEP, which was kept for a window with the project ROOT.
    pub fn back(step: &places::Step, root: Option<&Path>) -> RowId {
        RowId {
            path: step.file.full(root),
            what: match &step.what {
                places::What::Run(id) => What::Run(*id),
                places::What::Step(id) => What::Step(*id),
                places::What::Saved(ms) => What::Saved(*ms),
                places::What::Branch(ms) => What::Branch(*ms),
                places::What::Gap(ms) => What::Gap(*ms),
                places::What::Tests(ms) => What::Tests(*ms),
                places::What::Commit(id) => What::Commit(id.clone()),
                places::What::Deleted => What::Deleted,
            },
        }
    }
}

/// What the hub knows of the file that the editor does not.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct HubMarks {
    pub names: BTreeMap<WriterId, String>,
    /// The oldest first.
    pub marks: Vec<HubMark>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct HubMark {
    pub time_ms: u64,
    pub kind: HubKind,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum HubKind {
    Commit(String),
    Tests { passed: u64, failed: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Sign {
    Nothing,
    Icon(&'static str),
    /// An agent, and its place among the agents of the file.
    Agent(String, usize),
}

/// A row of the list.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Item {
    pub key: RowId,
    pub time_ms: u64,
    /// Its changes; none: it is a moment.
    run: Option<Range<usize>>,
    /// How many changes are before the moment.
    at: usize,
    pub sign: Sign,
    pub words: String,
    pub more: String,
    pub undone: bool,
    /// A moment: it is drawn quieter than a change.
    pub quiet: bool,
    /// It is one change of the row above.
    pub nested: bool,
    /// It has more than one change to show.
    pub parts: bool,
    pub of: Of,
}

impl Item {
    pub fn is_change(&self) -> bool {
        self.run.is_some()
    }
}

/// The changes of the file, and the text that they lead to.
pub(super) struct Read {
    rope: Rope,
    line: Timeline,
    /// None: it is not UTF-8.
    now: Option<String>,
    /// How many rows of changes the whole file has.
    count: usize,
}

/// The rows of one file of a project, with the text to look through.
#[derive(Clone)]
pub(super) struct FileRows {
    open: Option<(DocId, u64)>,
    rows: Vec<(Item, String)>,
}

type Files = BTreeMap<PathBuf, Arc<FileRows>>;

/// A place that waits for a choice.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Question {
    pub place: usize,
    /// Its number among the places of the picture, and the empty lines under it.
    pub spot: usize,
    pub room: Range<usize>,
    pub words: String,
    /// The text of now there, and the one before, for a screen reader.
    pub now: String,
    pub before: String,
}

/// What the button does.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Goes {
    Nothing,
    /// The text of the file becomes that of the picture.
    Text,
    /// The file of the row opens, with its History at the row.
    Open,
    /// The file of the row is made again with this text.
    Make(String),
}

/// The selected row as the view shows it.
pub(super) struct Look {
    pub key: Option<RowId>,
    pub mode: Mode,
    pub title: String,
    pub picture: Arc<Picture>,
    /// The word beside an older text that waits.
    pub before: String,
    pub act: String,
    /// Why the button does nothing.
    pub off: Option<String>,
    /// How much the picture changes: the first word is strong.
    pub count: (String, String),
    pub asks: Vec<Question>,
    pub info: Vec<String>,
    pub goes: Goes,
    /// The old text of each place, by which a new answer is the same question.
    olds: Vec<(String, Option<EventId>)>,
    /// The undo steps that the row has.
    pub heads: Vec<EventId>,
    /// The text changed at one of the places since the user looked.
    pub changed: bool,
    /// The picture has only what the change did: the text around it is not known.
    alone: bool,
}

impl Look {
    fn new(key: Option<RowId>, mode: Mode, picture: Picture) -> Look {
        Look {
            key,
            mode,
            title: String::new(),
            picture: Arc::new(picture),
            before: String::new(),
            act: String::new(),
            off: None,
            count: (String::new(), String::new()),
            asks: Vec::new(),
            info: Vec::new(),
            goes: Goes::Nothing,
            olds: Vec::new(),
            heads: Vec::new(),
            changed: false,
            alone: false,
        }
    }

    /// The button waits for WHY.
    fn off(mut self, why: String) -> Look {
        (self.goes, self.off) = (Goes::Nothing, Some(why));
        self
    }

    /// Whether the button does something now.
    pub fn can(&self) -> bool {
        self.goes != Goes::Nothing && self.asks.is_empty()
    }
}

/// The answer.
pub(super) struct Done {
    /// With the row that was selected, and the choices that still hold.
    pub want: Want,
    read: Option<Arc<Read>>,
    files: Arc<Files>,
    pub items: Arc<Vec<Item>>,
    /// A search found more than it shows.
    pub cut: bool,
    /// How many changes the history has, and in how many files; none: they were not all counted.
    pub all: Option<(usize, usize)>,
    /// Why the list ends.
    pub end: String,
    pub look: Look,
}

impl Done {
    /// The agents of the rows that have no name yet, each one with a file that it wrote, the newest first.
    pub fn nameless(&self) -> Vec<(WriterId, PathBuf)> {
        let mut out: Vec<(WriterId, PathBuf)> = Vec::new();
        for item in self.items.iter() {
            let none = matches!(
                &item.of,
                Of::Change {
                    who: Who::Agent(None),
                    ..
                }
            );
            if let What::Run(id) | What::Step(id) = &item.key.what
                && none
                && !out.iter().any(|(w, _)| *w == id.writer)
            {
                out.push((id.writer, item.key.path.clone()));
            }
        }
        out
    }
}

/// A step that took a change out in this run of the editor: the undo steps of the change, and the newest event after it.
#[derive(Clone, Debug)]
pub(super) struct Taken {
    pub heads: Vec<EventId>,
    pub after: EventId,
}

/// What an undo of the newest change of a part does.
pub(super) enum Newest {
    Nothing,
    /// A later change touches it: the user has to answer.
    Asks(RowId),
    /// The edits, and the undo steps that they take out.
    Edits(Vec<vefr::Edit>, Vec<EventId>),
}

pub(super) struct Job {
    pub want: Want,
    /// The text of now of an open file.
    pub rope: Option<Rope>,
    pub source: Source,
    pub taken: Vec<Taken>,
    pub hub: Arc<HubMarks>,
    pub before: Option<Arc<Done>>,
    pub now_ms: u64,
    /// The files of a project that the hub says are private now ([`judged`]): none of their older text shows.
    pub private: BTreeSet<PathBuf>,
}

/// JOB with the files of its project that are private now, as the hub behind LINK says. With no answer of the hub
/// nothing is known, as in the History of one file.
pub(super) async fn judged(link: &Link, job: Job) -> villa::Result<Job> {
    let listed = saman::blocking::FS.run("app:history-files", move |b| {
        let files = match &job.want.text {
            Text::Project { root, .. } => {
                job.source.catch_up(b)?;
                let all = job.source.files(b).into_iter();
                all.filter(|p| p.starts_with(root)).collect()
            }
            Text::File { .. } => Vec::new(),
        };
        Ok::<_, villa::Error>((job, files))
    });
    let (mut job, files) = listed.await??;
    let told = crate::private::answered(link, files, Vec::new()).await;
    let private = |(path, word): (PathBuf, Option<Privacy>)| {
        word.filter(|w| *w != Privacy::Normal).map(|_| path)
    };
    job.private = told.files.into_iter().filter_map(private).collect();
    Ok(job)
}

/// Who made the change C, and which one of the agents of the file it is.
fn who_of(c: &Change, names: &BTreeMap<WriterId, String>) -> Who {
    if c.user {
        Who::You
    } else if c.made == Made::Disk {
        Who::Program
    } else {
        Who::Agent(names.get(&c.writer).cloned())
    }
}

/// The rows of one timeline.
struct Rows<'a> {
    line: &'a Timeline,
    path: &'a Path,
    names: &'a BTreeMap<WriterId, String>,
    agents: Vec<WriterId>,
    now_ms: u64,
}

impl<'a> Rows<'a> {
    fn new(
        line: &'a Timeline,
        path: &'a Path,
        names: &'a BTreeMap<WriterId, String>,
        now_ms: u64,
    ) -> Rows<'a> {
        let mut agents = Vec::new();
        for c in line.changes.iter().filter(|c| !c.user) {
            if c.made != Made::Disk && !agents.contains(&c.writer) {
                agents.push(c.writer);
            }
        }
        Rows {
            line,
            path,
            names,
            agents,
            now_ms,
        }
    }

    fn key(&self, what: What) -> RowId {
        RowId {
            path: self.path.to_path_buf(),
            what,
        }
    }

    fn change(&self, run: Range<usize>, did: &Did, nested: bool) -> Item {
        let changes = &self.line.changes;
        let (first, last) = (&changes[run.start], &changes[run.end - 1]);
        let who = who_of(first, self.names);
        let undone = first.undone;
        let mut words = format!(
            "{} {}",
            who.name(),
            words::did_words(&who, &first.made, did)
        );
        if undone {
            words = format!("undone: {words}");
        }
        let what = if nested { What::Step } else { What::Run };
        Item {
            key: self.key(what(first.id)),
            time_ms: last.time_ms,
            at: run.start,
            sign: match &who {
                Who::You => Sign::Nothing,
                Who::Program => Sign::Icon("external-link"),
                Who::Agent(_) => {
                    let place = self.agents.iter().position(|w| *w == first.writer);
                    Sign::Agent(who.name().to_owned(), place.unwrap_or(0))
                }
            },
            words,
            more: format!("line {}", first.line + 1),
            undone,
            quiet: false,
            nested,
            parts: run.len() > 1 && !nested,
            of: Of::Change { who, undone },
            run: Some(run),
        }
    }

    fn moment(
        &self,
        what: What,
        at: usize,
        time_ms: u64,
        icon: &'static str,
        words: String,
    ) -> Item {
        Item {
            of: match what {
                What::Saved(_) => Of::Saved,
                What::Commit(_) => Of::Commit,
                _ => Of::Moment,
            },
            key: self.key(what),
            time_ms,
            run: None,
            at,
            sign: if icon.is_empty() {
                Sign::Nothing
            } else {
                Sign::Icon(icon)
            },
            words,
            more: String::new(),
            undone: false,
            quiet: true,
            nested: false,
            parts: false,
        }
    }

    fn hub(&self, mark: &HubMark) -> Item {
        let changes = &self.line.changes;
        let at = changes.partition_point(|c| c.time_ms <= mark.time_ms);
        let (what, icon, words) = match &mark.kind {
            HubKind::Commit(sha) => {
                let short: String = sha.chars().take(SHA).collect();
                (
                    What::Commit(sha.clone()),
                    "git-commit-horizontal",
                    format!("commit {short}"),
                )
            }
            HubKind::Tests { passed, failed: 0 } => {
                let words = format!("{} green", plural(*passed as usize, "test"));
                (What::Tests(mark.time_ms), "circle-check", words)
            }
            HubKind::Tests { passed, failed } => {
                let all = plural((passed + failed) as usize, "test");
                let words = format!("{failed} of {all} failed");
                (What::Tests(mark.time_ms), "circle-x", words)
            }
        };
        self.moment(what, at, mark.time_ms, icon, words)
    }

    /// The rows that WANT asks for, the newest first.
    fn all(&self, want: &Want, hub: &HubMarks) -> Vec<Item> {
        let line = self.line;
        let scope = want.part.clone().map(|p| line.scope(p));
        let words = want.words.to_lowercase();
        let mut hub = hub.marks.iter().rev().peekable();
        let mut out: Vec<Item> = Vec::new();
        for row in line.rows(scope.as_ref()) {
            let item = match row {
                Row::Changes(run) => {
                    let did = line.did(&run);
                    if !has(&did, &words) {
                        continue;
                    }
                    self.change(run, &did, false)
                }
                _ if !words.is_empty() => continue,
                Row::Mark(i) => {
                    let m = &line.marks[i];
                    let (what, icon, words) = match &m.kind {
                        MarkKind::Saved => (What::Saved(m.time_ms), "save", "saved".to_owned()),
                        MarkKind::Branch(name) => {
                            let words = format!("branch {}", words::branch_name(name));
                            (What::Branch(m.time_ms), "git-branch", words)
                        }
                    };
                    self.moment(what, m.at, m.time_ms, icon, words)
                }
                Row::Gap(i) => {
                    let g = &line.gaps[i];
                    let words = words::gap_row(g, self.now_ms);
                    self.moment(What::Gap(g.to_ms), g.at, g.to_ms, "", words)
                }
            };
            while let Some(mark) = hub.next_if(|m| words.is_empty() && m.time_ms > item.time_ms) {
                // of the moments with no change of a part between them the newest one is enough
                let one = scope.is_some() && out.last().is_some_and(|o| o.quiet);
                if !one {
                    out.push(self.hub(mark));
                }
            }
            let steps = item
                .run
                .clone()
                .filter(|_| item.parts && want.open.contains(&item.key));
            out.push(item);
            for i in steps.into_iter().flatten().rev() {
                let one = i..i + 1;
                out.push(self.change(one.clone(), &line.did(&one), true));
            }
        }
        out
    }
}

/// Whether the change DID something to a text with WORDS, which are lower case.
fn has(did: &Did, words: &str) -> bool {
    words.is_empty()
        || did.came.to_lowercase().contains(words)
        || did.went.to_lowercase().contains(words)
}

/// The sentence of the newest time of LINE that nothing is known of.
fn gap_of(line: &Timeline, now_ms: u64) -> String {
    let gap = line.gaps.last();
    gap.map_or_else(
        || "The history has nothing of this time.".to_owned(),
        |g| words::gap_words(g, now_ms),
    )
}

const SECRET: &str = "This change has a secret text that is not kept.";
const UNDONE: &str = "This change is undone already.";
const SAME: &str = "The text is the same now.";
const NOT_TEXT: &str = "The older text of this file cannot be shown.";

/// TEXT with a dot for each character of a secret that was not kept.
fn dotted(text: &str) -> String {
    text.replace(MASK, "\u{2022}")
}

/// What the change at the row did, alone.
fn only(line: &Timeline, item: &Item) -> Picture {
    let did = item.run.as_ref().map(|r| line.did(r)).unwrap_or_default();
    Picture::only(&dotted(&did.went), &dotted(&did.came))
}

/// The change at the row stands alone and nothing can be done with it, because of WHY.
fn alone(mode: Mode, line: &Timeline, item: &Item, why: String) -> Look {
    let mut look = Look::new(None, mode, only(line, item));
    look.alone = true;
    look.off(why)
}

/// How many changes the rows of FILES have, and in how many files; none when a project has more than its rows show.
fn all_of(files: &Files) -> Option<(usize, usize)> {
    let changes = |f: &FileRows| f.rows.iter().filter(|(i, _)| i.is_change()).count();
    let counts: Vec<usize> = files.values().map(|f| changes(f)).collect();
    let all = counts.iter().sum();
    let with = counts.iter().filter(|n| **n > 0).count();
    (all < PROJECT_ROWS).then_some((all, with))
}

fn count_of(p: &Picture) -> (String, String) {
    let places = plural(p.spots.len(), "place");
    (plural(p.count, "line"), format!(" in {places}"))
}

/// The items of LIST with the row that KEY says: itself, or the row that has its change now.
fn find<'a>(items: &'a [Item], key: &RowId, line: Option<&Timeline>) -> Option<&'a Item> {
    if let Some(item) = items.iter().find(|i| i.key == *key) {
        return Some(item);
    }
    let (What::Run(id) | What::Step(id)) = &key.what else {
        return None;
    };
    let at = line?.place(*id)?;
    items
        .iter()
        .find(|i| i.run.as_ref().is_some_and(|r| r.contains(&at)))
}

impl Job {
    /// The answer. An error says that the history cannot be read.
    pub fn run(mut self, b: &saman::Blocking) -> villa::Result<Done> {
        let before = self.before.take();
        let same = before
            .as_ref()
            .filter(|d| d.want.same_text(&self.want))
            .cloned();
        let mut files = Arc::default();
        let read = match (&self.want.text, &same) {
            (Text::File { .. }, Some(d)) => d.read.clone(),
            (Text::File { path, .. }, None) => Some(Arc::new(self.read(b, path)?)),
            (Text::Project { .. }, Some(d)) if d.want.hub == self.want.hub => {
                files = Arc::clone(&d.files);
                None
            }
            (Text::Project { root, open }, _) => {
                self.source.catch_up(b)?;
                // the rows have the names that the hub said
                let same = |w: &Want| w.again == self.want.again && w.hub == self.want.hub;
                let old = before.as_ref().filter(|d| same(&d.want));
                let old = old.map(|d| Arc::clone(&d.files)).unwrap_or_default();
                files = Arc::new(self.project(b, root, open, &old));
                None
            }
        };
        let rows = same.filter(|d| d.want.same_rows(&self.want));
        let (items, cut) = match (rows, &read, &self.want.text) {
            (Some(d), ..) => (Arc::clone(&d.items), d.cut),
            (None, Some(read), Text::File { path, .. }) => {
                let rows = Rows::new(&read.line, path, &self.hub.names, self.now_ms);
                self.cut(rows.all(&self.want, &self.hub))
            }
            _ => self.cut(self.of_files(&files)),
        };
        let line = read.as_ref().map(|r| &r.line);
        let picked = self.want.picked.as_ref();
        let picked = picked
            .and_then(|k| find(&items, k, line))
            .or_else(|| items.iter().find(|i| i.is_change()))
            .or(items.first());
        let look = match (&read, picked) {
            (Some(read), Some(item)) => {
                // a picture of a history that was deleted since is no measure for this one
                let before = before.as_ref().filter(|d| d.want.again == self.want.again);
                let before = before
                    .map(|d| &d.look)
                    .filter(|l| l.key.as_ref() == Some(&item.key) && l.mode == self.want.mode);
                self.look(read, item, before)
            }
            (None, Some(item)) => self.look_at_file(b, item)?,
            (read, None) => {
                let now = read.as_ref().and_then(|r| r.now.clone());
                let now = now.unwrap_or_default();
                Look::new(None, self.want.mode, Picture::of(now.clone(), now))
            }
        };
        let gone = line.and_then(|l| l.gone);
        let end = match gone {
            Some(gone) if self.want.words.is_empty() => words::gone_words(gone),
            _ => String::new(),
        };
        let mut want = self.want;
        want.picked.clone_from(&look.key);
        if look.changed && look.mode == Mode::TakeOut {
            want.choices.clear();
        }
        let all = match &read {
            Some(read) => Some((read.count, 1)),
            None => all_of(&files),
        };
        Ok(Done {
            want,
            read,
            files,
            items,
            cut,
            all,
            end,
            look,
        })
    }

    /// The newest changes of the user in the part that the job is for, taken out of the text.
    pub fn newest(self, b: &saman::Blocking) -> villa::Result<Newest> {
        let (Text::File { path, .. }, Some(part)) = (&self.want.text, self.want.part.clone())
        else {
            return Ok(Newest::Nothing);
        };
        let read = self.read(b, path)?;
        let line = &read.line;
        let Some(run) = line.newest_in(&line.scope(part)) else {
            return Ok(Newest::Nothing);
        };
        let changes = &line.changes[run.clone()];
        let out = line.take_out(&read.rope, &run).ok();
        let Some(out) = out.filter(|out| out.asks().is_empty()) else {
            return Ok(Newest::Asks(RowId {
                path: path.clone(),
                what: What::Run(changes[0].id),
            }));
        };
        let mut heads: Vec<EventId> = changes.iter().map(|c| c.head).collect();
        heads.dedup();
        Ok(Newest::Edits(out.edits(|_| false), heads))
    }

    fn cut(&self, mut items: Vec<Item>) -> (Arc<Vec<Item>>, bool) {
        let most = self.want.found;
        let cut = !self.want.words.is_empty() && items.len() > most;
        if cut {
            items.truncate(most);
        }
        (Arc::new(items), cut)
    }

    fn read(&self, b: &saman::Blocking, path: &Path) -> villa::Result<Read> {
        self.source.catch_up(b)?;
        let mut line = self.source.timeline(b, path)?;
        for taken in &self.taken {
            let step = line.changes.iter().rev().find(|c| {
                c.made == Made::TakenOut
                    && c.writer == taken.after.writer
                    && c.id.seq <= taken.after.seq
            });
            if let Some(step) = step.map(|c| c.id) {
                for head in &taken.heads {
                    line.pair(*head, step);
                }
            }
        }
        let rope = self.rope.clone().unwrap_or_else(|| Rope::from_bytes(b""));
        line.settle(&rope);
        let now = String::from_utf8(rope.to_vec()?).ok();
        let changes = |r: &Row| matches!(r, Row::Changes(_));
        let count = line.rows(None).iter().filter(|r| changes(r)).count();
        Ok(Read {
            rope,
            line,
            now,
            count,
        })
    }

    /// The newest rows of the files under ROOT. A file that is in OLD at the same version is not read again.
    fn project(
        &self,
        b: &saman::Blocking,
        root: &Path,
        open: &BTreeMap<PathBuf, (DocId, u64)>,
        old: &Files,
    ) -> Files {
        let mut out = Files::new();
        let mut held = 0;
        for path in self.source.files(b) {
            if !path.starts_with(root) || self.private.contains(&path) {
                continue;
            }
            let version = open.get(&path).copied();
            let there = version.is_some() || self.source.is_there(b, &path);
            let known = old.get(&path).filter(|f| f.open == version);
            let known = known.filter(|f| f.is_gone() != there);
            let file = match known {
                Some(f) => Arc::clone(f),
                None => match self.file_rows(b, &path, version, there) {
                    Ok(f) => Arc::new(f),
                    Err(e) => {
                        tracing::warn!("the history of a file is not in the list: {e}");
                        continue;
                    }
                },
            };
            held += file.rows.len();
            out.insert(path, file);
            // the texts of many files are not in memory at one time
            if held > 2 * PROJECT_ROWS {
                held = newest(&mut out);
            }
        }
        newest(&mut out);
        out
    }

    fn file_rows(
        &self,
        b: &saman::Blocking,
        path: &Path,
        open: Option<(DocId, u64)>,
        there: bool,
    ) -> villa::Result<FileRows> {
        let line = self.source.timeline(b, path)?;
        let of = Rows::new(&line, path, &self.hub.names, self.now_ms);
        let name = name_of(path);
        let mut rows = Vec::new();
        if let Some(last) = line.changes.last().filter(|_| !there) {
            let mut item = of.moment(
                What::Deleted,
                line.changes.len(),
                last.time_ms,
                "trash-2",
                format!("{name} \u{b7} deleted"),
            );
            item.quiet = false;
            rows.push((item, name.clone()));
        }
        for row in line.rows(None) {
            let Row::Changes(run) = row else { continue };
            let did = line.did(&run);
            let mut item = of.change(run, &did, false);
            (item.more, item.parts) = (name.clone(), false);
            let both = [did.came.as_str(), "\n", did.went.as_str()];
            let text = both.iter().flat_map(|t| t.chars()).take(PROJECT_TEXT);
            rows.push((item, text.collect()));
            if rows.len() >= PROJECT_ROWS {
                break;
            }
        }
        Ok(FileRows { open, rows })
    }

    /// The rows of FILES with the words of the search, the newest first.
    fn of_files(&self, files: &Files) -> Vec<Item> {
        let words = self.want.words.to_lowercase();
        // the list of before can have a file that is private now
        let shown = files.iter().filter(|(p, _)| !self.private.contains(*p));
        let rows = shown.flat_map(|(_, f)| &f.rows);
        let rows =
            rows.filter(|(_, text)| words.is_empty() || text.to_lowercase().contains(&words));
        let mut items: Vec<Item> = rows.map(|(item, _)| item.clone()).collect();
        items.sort_by_key(|i| std::cmp::Reverse(i.time_ms));
        items
    }

    /// The row ITEM of a project: what it did, or the text of a file that is gone.
    fn look_at_file(&self, b: &saman::Blocking, item: &Item) -> villa::Result<Look> {
        let path = &item.key.path;
        let name = name_of(path);
        let line = self.source.timeline(b, path)?;
        let key = Some(item.key.clone());
        let when = words::when(item.time_ms, self.now_ms);
        if item.key.what == What::Deleted {
            let text = self.source.last_text(b, path)?;
            let text = text.and_then(|t| String::from_utf8(t).ok());
            let Some(text) = text.or_else(|| line.last_text()) else {
                let look = Look::new(key, self.want.mode, Picture::default());
                let why = "Its text is in its commit, in Source Control.";
                return Ok(look.off(why.to_owned()));
            };
            let picture = Picture::of(String::new(), text.clone());
            let mut look = Look::new(key, self.want.mode, picture);
            look.count = count_of(&look.picture);
            (look.title, look.act) = (format!("as it was at {when}"), format!("Make {name} again"));
            look.goes = Goes::Make(text);
            return Ok(look);
        }
        let rows = Rows::new(&line, path, &self.hub.names, self.now_ms);
        let place = match &item.key.what {
            What::Run(id) | What::Step(id) => line.place(*id),
            _ => None,
        };
        let run = line.rows(None).into_iter().find_map(|r| match r {
            Row::Changes(run) if place.is_some_and(|at| run.contains(&at)) => Some(run),
            _ => None,
        });
        let Some(run) = run else {
            let look = Look::new(key, self.want.mode, Picture::default());
            return Ok(look.off("The history of this file changed. Look again.".to_owned()));
        };
        let did = line.did(&run);
        let item = rows.change(run, &did, false);
        let mut look = Look::new(key, self.want.mode, only(&line, &item));
        look.count = count_of(&look.picture);
        look.title = words::title_alone(&when);
        (look.act, look.goes) = (format!("Open History of {name}"), Goes::Open);
        Ok(look)
    }

    /// The row ITEM of the file. BEFORE is what the user saw of it until now.
    fn look(&self, read: &Read, item: &Item, before: Option<&Look>) -> Look {
        let mode = self.want.mode;
        let time = words::when(item.time_ms, self.now_ms);
        let mut look = match (&read.now, mode) {
            (None, _) => Look::new(None, mode, Picture::default()).off(NOT_TEXT.to_owned()),
            (Some(now), Mode::TakeOut) => self.taken_out(read, now, item, before),
            (Some(now), _) => self.gone_back(read, now, item, before),
        };
        look.key = Some(item.key.clone());
        look.act = words::button(mode, &item.of);
        look.title = match (look.alone, item.is_change()) {
            (false, _) => words::title(mode, &item.of, &time),
            // no text of that time shows
            (true, true) => words::title_alone(&time),
            (true, false) => String::new(),
        };
        if let Some(run) = &item.run {
            for c in &read.line.changes[run.clone()] {
                if !look.heads.contains(&c.head) {
                    look.heads.push(c.head);
                }
            }
        }
        look
    }

    /// The text as it was at the row ITEM: before a change, with one that is undone, or at a moment.
    fn gone_back(&self, read: &Read, now: &str, item: &Item, before: Option<&Look>) -> Look {
        let (line, mode) = (&read.line, self.want.mode);
        let at = match &item.run {
            Some(run) if item.undone => run.end,
            Some(run) => run.start,
            None => item.at,
        };
        let scope = self.want.part.clone().map(|p| line.scope(p));
        let Ok(then) = line.state_in(&read.rope, at, scope.as_ref()) else {
            return alone(mode, line, item, gap_of(line, self.now_ms));
        };
        let text = then.text.to_vec().ok();
        let Some(text) = text.and_then(|t| String::from_utf8(t).ok()) else {
            return Look::new(None, mode, Picture::default()).off(NOT_TEXT.to_owned());
        };
        if mode == Mode::Compare {
            let picture = Picture::of(dotted(&text), now.to_owned());
            let mut look = Look::new(None, mode, picture);
            look.count = count_of(&look.picture);
            if look.picture.is_nothing() {
                return look.off(SAME.to_owned());
            }
            return look;
        }
        if then.secret {
            let picture = Picture::of(now.to_owned(), dotted(&text));
            return Look::new(None, mode, picture).off(SECRET.to_owned());
        }
        // what the user looked at stays: what was typed since at another place is in it, at the same place it is a
        // question
        let seen = before.filter(|l| l.off.is_none() || l.picture.is_nothing());
        let seen = seen.map(|l| l.picture.texts());
        let moved = seen.map(|(old, new)| moved_along(old, new, now));
        let changed = moved == Some(None);
        let picture = Picture::of(now.to_owned(), moved.flatten().unwrap_or(text));
        let mut look = Look::new(None, mode, picture);
        look.changed = changed;
        look.count = count_of(&look.picture);
        look.goes = Goes::Text;
        if look.picture.is_nothing() {
            return look.off(SAME.to_owned());
        }
        look
    }

    /// The text without the change of the row ITEM.
    fn taken_out(&self, read: &Read, now: &str, item: &Item, before: Option<&Look>) -> Look {
        let (line, mode) = (&read.line, Mode::TakeOut);
        let Some(run) = &item.run else {
            let same = Picture::of(now.to_owned(), now.to_owned());
            let why = "Only a change can be taken out.";
            return Look::new(None, mode, same).off(why.to_owned());
        };
        let out = match line.take_out(&read.rope, run) {
            Ok(out) => out,
            Err(why) => {
                let why = match why {
                    Cannot::Undone => UNDONE.to_owned(),
                    Cannot::Secret => SECRET.to_owned(),
                    Cannot::Gap | Cannot::Unknown => gap_of(line, self.now_ms),
                };
                return alone(mode, line, item, why);
            }
        };
        let by = |i: Option<usize>| i.map(|i| line.changes[i].id);
        let olds: Vec<_> = out
            .places
            .iter()
            .map(|p| (p.old.clone(), by(p.by)))
            .collect();
        // the choices are for the places that the user saw
        let changed = before.is_some_and(|l| l.off.is_none() && l.olds != olds);
        let none = BTreeMap::new();
        let choices = if changed { &none } else { &self.want.choices };
        let choice = |place: usize| choices.get(&place).copied();
        let Some(picture) = out.picture(&read.rope, choice) else {
            return alone(mode, line, item, gap_of(line, self.now_ms));
        };
        let mut look = Look::new(None, mode, picture);
        (look.changed, look.olds, look.goes) = (changed, olds, Goes::Text);
        let who = who_of(&line.changes[run.start], &self.hub.names);
        look.before = words::before(&who);
        if out.found {
            look.info.push(words::found_words(&who));
        }
        if let Some(c) = out.same.map(|i| &line.changes[i]) {
            let time = words::when(c.time_ms, self.now_ms);
            look.info.push(format!(
                "The same text came in at line {} at {time}.",
                c.line + 1
            ));
        }
        look.asks = self.questions(line, &out, &look.picture);
        look.count = match look.asks.len() {
            0 => count_of(&look.picture),
            n => {
                let places = plural(look.picture.spots.len(), "place");
                let need = if n == 1 { "needs" } else { "need" };
                (format!("{places},"), format!(" {n} {need} you"))
            }
        };
        if look.picture.is_nothing() {
            return look.off(SAME.to_owned());
        }
        look
    }

    fn questions(&self, line: &Timeline, out: &TakeOut, picture: &Picture) -> Vec<Question> {
        let texts: Vec<&str> = picture.text.lines().collect();
        let of = |lines: Range<usize>, kind| {
            let lines = lines.filter(|l| picture.lines[*l].kind == kind);
            lines.map(|l| texts[l]).collect::<Vec<_>>().join("\n")
        };
        let spots = picture.spots.iter().enumerate();
        spots
            .filter_map(|(spot, s)| {
                let place = s.ask?;
                let c = &line.changes[out.places.get(place)?.by?];
                let first = picture.lines[s.lines.start].number.unwrap_or(1);
                let who = who_of(c, &self.hub.names);
                let time = words::when(c.time_ms, self.now_ms);
                Some(Question {
                    place,
                    spot,
                    room: s.lines.end - 2..s.lines.end,
                    words: words::again_words(first as usize, &who, &time),
                    now: of(s.lines.clone(), skjal::history::Kind::Now),
                    before: of(s.lines.clone(), skjal::history::Kind::Before),
                })
            })
            .collect()
    }
}

impl FileRows {
    /// The rows say that the file is gone.
    fn is_gone(&self) -> bool {
        let first = self.rows.first();
        first.is_some_and(|(item, _)| item.key.what == What::Deleted)
    }
}

/// Only the newest rows of FILES stay, as many as a project shows; how many there are.
fn newest(files: &mut Files) -> usize {
    let rows = files.values().flat_map(|f| &f.rows);
    let mut times: Vec<u64> = rows.map(|(item, _)| item.time_ms).collect();
    if times.len() <= PROJECT_ROWS {
        return times.len();
    }
    times.sort_unstable_by(|a, b| b.cmp(a));
    let last = times[PROJECT_ROWS - 1];
    for file in files.values_mut() {
        if file.rows.iter().any(|(item, _)| item.time_ms < last) {
            let file = Arc::make_mut(file);
            file.rows.retain(|(item, _)| item.time_ms >= last);
        }
    }
    files.values().map(|f| f.rows.len()).sum()
}

#[cfg(test)]
mod tests {
    use skra::history::Entry;
    use skra::{Step, StepEdit, StepKind, Version};

    use super::super::source::Held;
    use super::*;

    const AGENT: WriterId = WriterId([2; 16]);

    // Proves: the page of a project asks for the name of an agent that it does not know, with a file that the agent wrote,
    // and has the name in its rows when it came, also when no file changed.
    #[test]
    fn a_project_asks_for_the_names_of_its_agents_and_shows_them() {
        saman::entry(|b| {
            let file = PathBuf::from("/p/a.rs");
            let edit = StepEdit {
                at: 0,
                del: String::new(),
                ins: "one\n".to_owned(),
                secret: (false, false),
            };
            let step = Step {
                doc: DocId(1),
                first: EventId {
                    writer: AGENT,
                    seq: 1,
                },
                parents: Version(Vec::new()),
                time_ms: 1000,
                kind: StepKind::Typed { continues: false },
                user: false,
                made: Made::Other,
                group: None,
                line: 0,
                edits: vec![edit],
                before: Vec::new(),
                after: Vec::new(),
            };
            let mut held = Held::default();
            held.file(file.clone(), vec![Entry::Step(step)], None);
            let held = Arc::new(held);
            let job = |hub: u64, names: HubMarks, before: Option<Arc<Done>>| {
                let mut want = Want::of(Text::Project {
                    root: PathBuf::from("/p"),
                    open: BTreeMap::new(),
                });
                want.hub = hub;
                let job = Job {
                    want,
                    rope: None,
                    source: Source::Made(Arc::clone(&held)),
                    taken: Vec::new(),
                    hub: Arc::new(names),
                    before,
                    now_ms: 2000,
                    private: BTreeSet::new(),
                };
                job.run(b).unwrap()
            };
            let first = job(0, HubMarks::default(), None);
            let words = |d: &Done| d.items[0].words.clone();
            assert!(words(&first).starts_with("an agent "), "{}", words(&first));
            assert_eq!(first.nameless(), [(AGENT, file.clone())]);
            assert_eq!(first.all, Some((1, 1)));
            let mut names = HubMarks::default();
            names.names.insert(AGENT, "Claude".to_owned());
            let then = job(1, names, Some(Arc::new(first)));
            assert!(words(&then).starts_with("Claude "), "{}", words(&then));
            assert_eq!(then.nameless(), []);
        })
        .unwrap();
    }
}
