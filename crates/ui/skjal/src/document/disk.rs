//! The file of a document has another text than the document knows: another program wrote it, or git changed the branch.
//!
//! One decision for every source (a watch, a restart, a save that was refused, a new `HEAD`): [`Document::look`]. What
//! it needs of two or three texts is a [`Merge`], which runs off the thread that has the documents and is taken only when
//! the document is still the one that it was made of ([`take_in`]).
//!
//! | The document | The file | What happens |
//! |---|---|---|
//! | any | the text that it knows | nothing; on another branch, only the branch is new |
//! | nothing unsaved | another text | the text comes in as one step by the disk; undo and the cursors stay |
//! | unsaved text | other lines changed | they come in as one step by the disk; an undo of the user leaves them |
//! | unsaved text | the same lines changed, or lines that touch | the user chooses |
//! | unsaved text | another branch, another text | the user chooses: no text goes from one branch into another |
//! | unsaved text | gone, or no text any more | the user chooses |
//!
//! git writes the files of a branch first and `HEAD` last. So a text that was taken before `HEAD` changed may be the new
//! branch's: then the step by the disk is taken back first ([`Took::LookAgain`]).

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hlidskjalf::compare::compare;
use hlidskjalf::merge3::{Region, Side, merge3};
use skra::{
    Disk, Head, Journal, KeptBase, KeptHead, KeptId, KeptText, Made, Step, StepEdit, StepKind,
    WhyKept,
};
use skra::{EventId, Version, WriterId, content_hash, content_hash_of};
use vefr::{Anchor, Bias, Edit, Rope};

use super::choice::{Chosen, KEEP_MINE};
use super::moves::moves;
use super::{Document, NewStep, Slot, now_ms, step_in};
use crate::delta::Delta;
use crate::head::{Git, place};
use crate::state::{Conflict, DocEvent, DocState, FileHash, Unreadable};

/// A text of a file, and its hash.
#[derive(Clone, Debug)]
pub struct FileText {
    pub text: Rope,
    pub hash: [u8; 32],
}

impl FileText {
    pub fn of(bytes: &[u8]) -> FileText {
        FileText {
            text: Rope::from_bytes(bytes),
            hash: content_hash(bytes),
        }
    }
}

/// What one look found at a file's path.
#[derive(Clone, Debug)]
pub enum Found {
    Text(FileText),
    Gone,
    /// The hash of what the file has, when that could be read.
    Unreadable {
        why: Unreadable,
        hash: Option<[u8; 32]>,
    },
}

impl Found {
    /// What a file with the content `bytes` has.
    pub fn of(bytes: &[u8]) -> Found {
        match std::str::from_utf8(bytes) {
            Ok(_) => Found::Text(FileText::of(bytes)),
            Err(_) => Found::Unreadable {
                why: Unreadable::NotText,
                hash: Some(content_hash(bytes)),
            },
        }
    }

    /// The hash of what the file has; none when it is gone or could not be read.
    pub fn hash(&self) -> FileHash {
        match self {
            Found::Text(t) => Some(t.hash),
            Found::Gone => None,
            Found::Unreadable { hash, .. } => *hash,
        }
    }
}

/// What a look found, with what git had at that moment (none: no git).
#[derive(Clone, Debug)]
pub struct OnDisk {
    pub found: Found,
    pub git: Option<Git>,
}

impl OnDisk {
    /// A look at a file that is in no checkout.
    pub fn of(found: Found) -> OnDisk {
        OnDisk { found, git: None }
    }
}

/// The other text that the user chooses about.
#[derive(Clone, Debug)]
pub(super) struct Seen {
    /// None: no file, or one that could not be read.
    pub hash: FileHash,
    pub text: Option<Rope>,
    pub git: Option<Git>,
    /// The two texts cannot be merged ([`Document::keeps_whole`]).
    pub whole: bool,
}

impl Seen {
    pub fn of(now: &OnDisk) -> Seen {
        Seen {
            hash: now.found.hash(),
            text: match &now.found {
                Found::Text(t) => Some(t.text.clone()),
                Found::Gone | Found::Unreadable { .. } => None,
            },
            git: now.git.clone(),
            whole: false,
        }
    }
}

/// The file's text before the document took a change of it in, to go back to when it was another branch's.
#[derive(Clone, Debug)]
pub(super) struct Before {
    file: FileText,
    head: Option<Head>,
    /// What git had at the take.
    git: Git,
}

impl Before {
    /// The take that a journal tells of after a restart: the text FILE and the head HEAD before it, and what git did then.
    pub(super) fn of_journal(file: FileText, head: Option<Head>, seen: skra::GitAtWork) -> Before {
        Before {
            file,
            head,
            git: Git::of_at_work(seen),
        }
    }
}

/// Lines that came in from the disk beside unsaved text.
#[derive(Clone, Debug)]
pub(super) struct Came {
    start: Anchor,
    end: Anchor,
    lines: usize,
    gone: bool,
}

/// A block of lines that came in from the disk, where it is now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameLines {
    /// The lines (from 0); empty when lines went away: it stands before the line that it starts at.
    pub rows: Range<usize>,
    /// How many lines changed: those that went away count.
    pub lines: usize,
}

/// What a merge is for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Turn {
    /// The file has another text.
    In,
    /// A text that was taken in was another branch's: it goes out again.
    Back,
    /// The user takes the file's text.
    Theirs,
    /// The user keeps their lines where both changed the same ones (`choice.rs`).
    Mine,
}

/// The texts to merge. It holds no document, so it runs on any thread ([`Merge::run`]).
#[derive(Debug)]
pub struct Merge {
    version: Version,
    disk: FileHash,
    base: Option<Rope>,
    ours: Rope,
    now: FileText,
    git: Option<Git>,
    moved: bool,
    turn: Turn,
}

/// What a merge gave, for [`take_in`].
#[derive(Debug)]
pub struct Merged {
    version: Version,
    disk: FileHash,
    now: FileText,
    git: Option<Git>,
    moved: bool,
    turn: Turn,
    fit: Result<Fit, NoFit>,
}

/// The changes of the file are on other lines than the user's.
#[derive(Debug, Default)]
struct Fit {
    /// What the document's text takes.
    edits: Vec<Edit>,
    /// What changed in the file.
    file: Vec<StepEdit>,
    /// Some of the user's text is still not in the file.
    mine: bool,
}

/// The two changed the same lines, or lines that touch.
#[derive(Clone, Copy, Debug)]
struct NoFit {
    /// Nobody can say which lines: the base is not known or empty, or the comparison came to its bound.
    whole: bool,
}

/// What [`take_in`] did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Took {
    /// The document changed since the merge began, and nothing was done: look again.
    Changed,
    /// The document knows the file's text now.
    In,
    /// The user must choose: the state says why.
    Apart,
    /// The text of another branch went out again: look again at what the file has.
    LookAgain,
}

/// A text with its lines, and at which char each line starts.
struct Lines<'a> {
    lines: Vec<&'a str>,
    /// One more than the lines: the last is the end.
    starts: Vec<usize>,
}

impl<'a> Lines<'a> {
    fn of(text: &'a str) -> Lines<'a> {
        let lines: Vec<&str> = text.split_inclusive('\n').collect();
        let mut starts = Vec::with_capacity(lines.len() + 1);
        let mut at = 0;
        starts.push(at);
        for l in &lines {
            at += l.chars().count();
            starts.push(at);
        }
        Lines { lines, starts }
    }

    fn text(&self, lines: &Range<usize>) -> String {
        self.lines[lines.clone()].concat()
    }

    /// The change that puts the text WITH in the place of LINES.
    fn edit(&self, lines: &Range<usize>, with: String) -> Edit {
        let at = self.starts[lines.start];
        Edit {
            at,
            del: self.starts[lines.end] - at,
            ins: with,
        }
    }
}

pub(super) fn text_of(rope: &Rope) -> villa::Result<String> {
    String::from_utf8(rope.to_vec()?)
        .map_err(|_| villa::Error::invalid("a text to compare is not UTF-8"))
}

/// What changes the text FROM to the text TO, as the edits of a step: from the last place to the first.
pub(super) fn steps_from(from: &str, to: &str) -> Vec<StepEdit> {
    let (a, z) = (Lines::of(from), Lines::of(to));
    compare(from, to)
        .iter()
        .rev()
        .map(|h| StepEdit {
            at: a.starts[h.a.start],
            del: a.text(&h.a),
            ins: z.text(&h.b),
            secret: (false, false),
        })
        .collect()
}

impl Fit {
    /// None when the two changed the same lines, or lines that touch. With KEEP the lines of the user stay there.
    fn of(base: &str, ours: &str, theirs: &str, keep: bool) -> Result<Fit, NoFit> {
        let (o, t) = (Lines::of(ours), Lines::of(theirs));
        let mut fit = Fit::default();
        let merge = merge3(base, ours, theirs);
        for region in merge.regions {
            match region {
                Region::Conflict { .. } if keep && !merge.coarse => fit.mine = true,
                Region::Conflict { .. } => {
                    return Err(NoFit {
                        // with an empty base each text is one new block
                        whole: merge.coarse || base.is_empty(),
                    });
                }
                Region::Clean {
                    from: Side::Theirs,
                    ours,
                    theirs,
                    ..
                } => fit.edits.push(o.edit(&ours, t.text(&theirs))),
                Region::Clean {
                    from: Side::Ours, ..
                } => fit.mine = true,
                Region::Clean { .. } | Region::Same { .. } => {}
            }
        }
        fit.file = steps_from(base, theirs);
        Ok(fit)
    }
}

impl Merge {
    /// The hash of the file's text.
    pub fn file_hash(&self) -> [u8; 32] {
        self.now.hash
    }
    /// Compares the texts: the work is in this call, so it is not for the thread that draws.
    pub fn run(self) -> villa::Result<Merged> {
        let (ours, theirs) = (text_of(&self.ours)?, text_of(&self.now.text)?);
        let base = self.base.as_ref().map(text_of).transpose()?;
        let keep = self.turn == Turn::Mine;
        let fit = if ours == theirs {
            // the document has it all already
            Ok(Fit {
                file: base.map_or_else(Vec::new, |base| steps_from(&base, &theirs)),
                mine: keep,
                ..Fit::default()
            })
        } else {
            base.ok_or(NoFit { whole: true })
                .and_then(|base| Fit::of(&base, &ours, &theirs, keep))
        };
        Ok(Merged {
            version: self.version,
            disk: self.disk,
            now: self.now,
            git: self.git,
            moved: self.moved,
            turn: self.turn,
            fit,
        })
    }
}

/// A text of the file that the document is about to know ([`Document::commit_disk`]).
#[derive(Debug)]
pub struct StagedDisk {
    /// What the document's text takes; none when it has it all.
    step: Option<Step>,
    file: Vec<StepEdit>,
    mine: bool,
    now: FileText,
    git: Option<Git>,
    turn: Turn,
    moved: bool,
    /// The journal must have it: the next steps stand on it.
    owes: bool,
    kept: bool,
}

impl StagedDisk {
    fn head(&self) -> Option<Head> {
        self.git.as_ref().and_then(|g| g.head.clone())
    }

    /// For each of PLACES, a char of the text as it is now: where a cursor in lines that change goes; none for the others,
    /// which move with the text.
    pub fn moves(&self, places: &[usize]) -> Vec<Option<usize>> {
        let edits = self.step.as_ref().map_or(&[][..], |s| &s.edits);
        moves(edits, places)
    }
}

/// What the start of a take gives.
enum Stage {
    /// What to take, and the journal that must have it first.
    Take(Box<StagedDisk>, Option<Arc<Journal>>),
    /// There is nothing to take, and what to do.
    Not(Took),
}

/// The text of a document that leaves its window ([`Document::keeping`]): it holds no document, so it runs on any thread.
#[derive(Debug)]
pub struct Keeping {
    what: KeptHead,
    base: Option<FileText>,
    ours: Rope,
    version: Version,
}

impl Keeping {
    /// The text as it is kept.
    pub fn text(&self) -> villa::Result<KeptText> {
        let ours = text_of(&self.ours)?;
        let base = self.base.as_ref().map(|f| text_of(&f.text)).transpose()?;
        let changed = compare(base.as_deref().unwrap_or_default(), &ours);
        let lines = changed
            .iter()
            .map(|h| h.a.len().max(h.b.len()) as u64)
            .sum();
        let hash = self.base.as_ref().map(|f| f.hash);
        Ok(KeptText {
            what: KeptHead {
                lines,
                ..self.what.clone()
            },
            base: hash.zip(base).map(|(hash, text)| KeptBase {
                hash,
                text: text.into_bytes(),
            }),
            text: ours.into_bytes(),
        })
    }

    /// Whether the text, or the text of the file that it was made on, holds a secret ([`stig::secret::content`]): such a
    /// text is kept nowhere.
    pub fn holds_secret(&self) -> villa::Result<bool> {
        let holds = |rope: &Rope| -> villa::Result<bool> {
            Ok(stig::secret::content(text_of(rope)?.as_bytes()))
        };
        let base = self.base.as_ref().map(|f| holds(&f.text)).transpose()?;
        Ok(holds(&self.ours)? || base == Some(true))
    }

    /// Puts it on the disk under ROOT: only after that may the document let go of the text.
    pub fn run(&self, b: &saman::Blocking, root: &std::path::Path) -> villa::Result<skra::KeptId> {
        self.text()?.put(b, root)
    }

    /// The version of the document that it has the text of ([`Document::version`]).
    pub fn version(&self) -> &Version {
        &self.version
    }
}

/// A kept text that goes back into its document ([`Document::giving_back`]). It holds no document.
#[derive(Debug)]
pub struct Giving {
    version: Version,
    disk: FileHash,
    ours: Rope,
    kept: KeptText,
}

/// What a kept text does to its document, for [`give_back_in`].
#[derive(Debug)]
pub struct Given {
    version: Version,
    disk: FileHash,
    edits: Vec<Edit>,
    /// The text that the kept one was made on, and what leads to it from the file's, when both changed the same lines: the
    /// user chooses then.
    stands: Option<(FileText, Vec<StepEdit>)>,
    /// The two texts cannot be merged ([`Document::keeps_whole`]).
    whole: bool,
    head: Option<Head>,
}

impl Giving {
    pub fn run(self) -> villa::Result<Given> {
        let not = |_| villa::Error::invalid("a kept text is not UTF-8");
        let ours = text_of(&self.ours)?;
        let text = String::from_utf8(self.kept.text).map_err(not)?;
        let base = self.kept.base;
        let (hash, base) = match base {
            Some(base) => (base.hash, String::from_utf8(base.text).map_err(not)?),
            // nobody knows what it was made on: the file's text is as good as none
            None => (content_hash(b""), String::new()),
        };
        let fit = Fit::of(&base, &ours, &text, false);
        let whole = || {
            let edits = steps_from(&ours, &text);
            edits
                .into_iter()
                .map(|e| Edit {
                    at: e.at,
                    del: e.del.chars().count(),
                    ins: e.ins,
                })
                .collect()
        };
        let stands = fit.is_err().then(|| {
            let file = FileText {
                text: Rope::from_bytes(base.as_bytes()),
                hash,
            };
            (file, steps_from(&ours, &base))
        });
        Ok(Given {
            version: self.version,
            disk: self.disk,
            whole: matches!(fit, Err(NoFit { whole: true })),
            edits: fit.map_or_else(|_| whole(), |f| f.edits),
            stands,
            head: self.kept.what.head,
        })
    }
}

/// Takes what a merge gave into the document that `slot` holds; `by` is the writer for the disk, or the user for a "Keep
/// mine" ([`Document::mine`]). The journal has it before the text shows it. The caller keeps other steps of the document out
/// until this returns (the store's one writer).
pub fn take_in<S: Slot>(
    b: &saman::Blocking,
    slot: &S,
    by: WriterId,
    merged: Merged,
) -> villa::Result<Took> {
    if slot.with(|d| Ok(d.owes_record()))? {
        super::keep_in(b, slot)?;
    }
    let space = slot.with(|d| Ok(d.space.clone()))?;
    let _turn = space.enter(b);
    let staged = slot.with(|d| d.stage_disk(by, merged))?;
    let (mut staged, journal) = match staged {
        Stage::Take(staged, journal) => (staged, journal),
        Stage::Not(took) => return Ok(took),
    };
    if let Some(j) = journal {
        let text = staged.now.text.clone();
        let record = slot.with(|d| {
            Ok(skra::DiskRecord {
                disk: d.disk_record(&staged),
                git: d.may_go_back(&staged).and_then(Git::at_work),
            })
        })?;
        staged.kept = j
            .append_disk_at_work(b, record, Box::new(move || text.to_vec()))
            .is_ok();
    }
    let back = staged.turn == Turn::Back;
    slot.commit_disk(*staged)?;
    Ok(if back { Took::LookAgain } else { Took::In })
}

/// The user keeps the whole text of the document that `slot` holds over the other one: the next save writes over that one
/// and no other. For a file whose same lines changed, [`Document::mine`] comes first.
pub fn keep_mine_in<S: Slot>(b: &saman::Blocking, slot: &S) -> villa::Result<()> {
    // what leads from the file's text that the document knows to the other one: a restart then has both
    let texts = slot.with(|d| Ok(d.file.clone().zip(d.other_text().cloned())))?;
    let edits = match texts {
        Some((from, to)) => steps_from(&text_of(&from)?, &text_of(&to)?),
        None => Vec::new(),
    };
    let record = slot.with(|d| {
        let chosen = d.choosing();
        d.transition(DocEvent::KeepMine)?;
        d.chosen = chosen;
        // an undo stops at the text of the choice
        d.history.seal_all();
        let file = d.disk;
        let journal = d.journal_of_step();
        Ok(file.zip(journal).map(|(file, j)| {
            let record = Disk {
                doc: d.id,
                path: d.binding.clone(),
                step: None,
                file,
                edits,
                clean: false,
                head: d.head.clone(),
                time_ms: now_ms(),
            };
            (record, j, d.buffer.rope().clone())
        }))
    })?;
    let Some((record, journal, text)) = record else {
        return Ok(());
    };
    let kept = journal.append_disk(b, record, Box::new(move || text.to_vec()));
    if kept.is_err() {
        slot.with(|d| {
            d.unkept = true;
            Ok(())
        })?;
    }
    Ok(())
}

/// The kept text goes back into the document that `slot` holds, as one step of the user `by`: one undo takes it out. False
/// when the document changed since, or has unsaved text: the text stays kept.
pub fn give_back_in<S: Slot>(
    b: &saman::Blocking,
    slot: &S,
    by: WriterId,
    given: Given,
) -> villa::Result<bool> {
    let same = |d: &Document| {
        d.version == given.version
            && d.disk == given.disk
            && matches!(d.state, DocState::Clean { .. })
    };
    if !slot.with(|d| Ok(same(d)))? {
        return Ok(false);
    }
    super::keep_in(b, slot)?;
    let mut other = None;
    if let Some((file, edits)) = given.stands {
        // what the text stands on is in the journal first: a crash after it leaves nothing unsaved, and one after the step
        // leaves the question
        let (record, journal) = slot.with(|d| {
            let record = Disk {
                doc: d.id,
                path: d.binding.clone(),
                step: None,
                file: file.hash,
                edits,
                clean: false,
                head: given.head.clone(),
                time_ms: now_ms(),
            };
            Ok((record, d.journal_of_step()))
        })?;
        let text = file.text.clone();
        let put = journal.map(|j| j.append_disk(b, record, Box::new(move || text.to_vec())));
        other = slot.with(|d| {
            d.unkept |= put.is_some_and(|p| p.is_err());
            let seen = d
                .disk
                .zip(d.file.clone())
                .map(|(hash, text)| FileText { text, hash });
            let head = std::mem::replace(&mut d.head, given.head.clone());
            d.disk = Some(file.hash);
            d.file = Some(file.text.clone());
            d.saved_node = None;
            Ok(seen.map(|s| (s, head)))
        })?;
    }
    let step = NewStep {
        user: true,
        ..NewStep::by(by, given.edits)
    };
    step_in(b, slot, step)?;
    if let Some((seen, head)) = other {
        slot.with(|d| {
            let hash = seen.hash;
            d.seen = Some(Seen {
                hash: Some(hash),
                text: Some(seen.text),
                git: head.map(Git::at),
                whole: given.whole,
            });
            d.transition(DocEvent::Outside {
                why: Conflict::DiskChanged { hash },
            })?;
            Ok(())
        })?;
    }
    Ok(true)
}

/// The newest text of the file `path` that is kept under `root` until git has the place of `head` again. One that cannot be
/// read stays in the list of the kept texts.
pub fn waiting(
    b: &saman::Blocking,
    root: &Path,
    path: &Path,
    head: &Head,
) -> villa::Result<Option<(KeptId, KeptText)>> {
    let here = |k: &KeptHead| {
        let its = k.head.as_ref().and_then(place);
        k.waits && its.is_some() && its == place(head)
    };
    let mut list = KeptText::of_file(b, root, path)?.texts;
    list.retain(|(_, k)| here(k));
    let Some((id, _)) = list.into_iter().next() else {
        return Ok(None);
    };
    let kept = KeptText::read(b, root, &id)?;
    Ok(Some((id, kept)))
}

impl Document {
    /// The one decision about what the file has (NOW): the state moves at once when no text must be compared, else the
    /// merge says what happens. A save that runs keeps what was seen, and its end tells.
    pub fn look(&mut self, now: &OnDisk) -> villa::Result<Option<Merge>> {
        let moved = self.is_moved(now.git.as_ref());
        let same = matches!(&now.found, Found::Text(t) if self.disk == Some(t.hash));
        let saving = matches!(self.state, DocState::Saving { .. });
        if !saving
            && moved
            && let (Some(git), Some(before)) = (&now.git, &self.before)
            && before.git.wrote(git)
        {
            let git = before.head.clone().map(Git::at);
            return Ok(Some(self.merge(
                before.file.clone(),
                git,
                false,
                Turn::Back,
            )));
        }
        if same && !moved {
            if let (None, Found::Text(t)) = (&self.file, &now.found) {
                self.file = Some(t.text.clone());
            }
            self.transition(DocEvent::DiskSame)?;
            return Ok(None);
        }
        let why = match &now.found {
            Found::Text(t) if saving => Conflict::DiskChanged { hash: t.hash },
            Found::Text(t) => {
                return Ok(Some(self.merge(
                    t.clone(),
                    now.git.clone(),
                    moved,
                    Turn::In,
                )));
            }
            Found::Gone if moved => Conflict::BranchChanged {
                hash: None,
                head: now.git.as_ref().and_then(|g| g.head.clone()),
            },
            // the user puts it back: the next save makes it
            Found::Gone if self.disk.is_none() && matches!(self.state, DocState::Dirty { .. }) => {
                return Ok(None);
            }
            Found::Gone => Conflict::Gone,
            Found::Unreadable { why, .. } => Conflict::Unreadable { why: why.clone() },
        };
        self.transition(DocEvent::Outside { why })?;
        self.seen = Some(Seen::of(now));
        Ok(None)
    }

    /// Whether git has another branch now than the one that the document's text is of.
    fn is_moved(&self, git: Option<&Git>) -> bool {
        let now = git.and_then(|g| g.head.as_ref());
        matches!((&self.head, now), (Some(a), Some(z)) if place(a) != place(z))
    }

    pub(super) fn merge(&self, now: FileText, git: Option<Git>, moved: bool, turn: Turn) -> Merge {
        let ours = self.buffer.rope().clone();
        Merge {
            version: self.version.clone(),
            disk: self.disk,
            base: match turn {
                Turn::Theirs => Some(ours.clone()),
                Turn::In | Turn::Back | Turn::Mine => {
                    let same = self.disk == Some(now.hash);
                    self.file.clone().or_else(|| same.then(|| now.text.clone()))
                }
            },
            ours,
            now,
            git,
            moved,
            turn,
        }
    }

    /// The file's text that the user chooses about: none when it has none that can be shown.
    pub fn other_text(&self) -> Option<&Rope> {
        self.seen.as_ref()?.text.as_ref()
    }

    /// The text that the file had when the document last read or wrote it.
    pub fn file_text(&self) -> Option<&Rope> {
        self.file.as_ref()
    }

    /// The git head that the file's text is of.
    pub fn head(&self) -> Option<&Head> {
        self.head.as_ref()
    }

    /// The user takes the file's text: the document's own goes away, so it must be kept first ([`Document::keeping`]). A
    /// file with no text to show leaves an empty one, and nothing unsaved.
    pub fn theirs(&self) -> Option<Merge> {
        if !matches!(self.state, DocState::Conflicted { .. }) {
            return None;
        }
        let seen = self.seen.as_ref();
        let text = seen.and_then(|s| {
            Some(FileText {
                hash: s.hash?,
                text: s.text.clone()?,
            })
        });
        let git = seen.and_then(|s| s.git.clone());
        let now = text.unwrap_or_else(|| FileText::of(b""));
        Some(self.merge(now, git, false, Turn::Theirs))
    }

    /// The unsaved text, to keep it beside the journals for the reason WHY.
    pub fn keeping(&self, why: WhyKept) -> Option<Keeping> {
        Some(Keeping {
            what: KeptHead {
                path: self.binding.clone()?,
                head: self.head.clone(),
                why,
                time_ms: now_ms(),
                lines: 0,
                waits: why == WhyKept::ShowedFile,
            },
            base: self
                .disk
                .zip(self.file.clone())
                .map(|(hash, text)| FileText { text, hash }),
            ours: self.buffer.rope().clone(),
            version: self.version.clone(),
        })
    }

    /// The file and the git head that a kept text may wait for ([`waiting`]); none while the document has unsaved text, or
    /// takes none.
    pub fn waits_for(&self) -> Option<(PathBuf, Head)> {
        let clean = matches!(self.state, DocState::Clean { .. });
        self.binding
            .clone()
            .zip(self.head.clone())
            .filter(|_| clean)
    }

    /// The kept text KEPT, to go back into this document; none while it has unsaved text of its own.
    pub fn giving_back(&self, kept: KeptText) -> Option<Giving> {
        matches!(self.state, DocState::Clean { .. }).then(|| Giving {
            version: self.version.clone(),
            disk: self.disk,
            ours: self.buffer.rope().clone(),
            kept,
        })
    }

    /// Whether the journal must have a new text of the file before the next step: not when nothing is unsaved and the next
    /// step's record says what it stands on anyway.
    fn owes_record(&self) -> bool {
        let clean = matches!(self.state, DocState::Clean { .. });
        self.journal.is_some() && !(clean && self.base.is_some())
    }

    /// The start of [`take_in`]: what the document is about to take, with the journal that must have it first.
    fn stage_disk(&mut self, by: WriterId, merged: Merged) -> villa::Result<Stage> {
        if self.version != merged.version || self.disk != merged.disk {
            return Ok(Stage::Not(Took::Changed));
        }
        let (turn, moved) = (merged.turn, merged.moved);
        let other = self.disk != Some(merged.now.hash);
        let fit = match merged.fit {
            Ok(fit) if turn != Turn::In || !(moved && other && fit.mine) => fit,
            // the user typed in the lines that go out: their text stays as it is
            Err(_) if turn == Turn::Back => Fit {
                mine: true,
                ..Fit::default()
            },
            fit => {
                let hash = merged.now.hash;
                let head = merged.git.as_ref().and_then(|g| g.head.clone());
                let why = if moved {
                    Conflict::BranchChanged {
                        hash: Some(hash),
                        head,
                    }
                } else {
                    Conflict::DiskChanged { hash }
                };
                self.transition(DocEvent::Outside { why })?;
                self.seen = Some(Seen {
                    hash: Some(hash),
                    text: Some(merged.now.text),
                    git: merged.git,
                    whole: fit.is_err_and(|no| no.whole),
                });
                return Ok(Stage::Not(Took::Apart));
            }
        };
        let edits = self.step_edits(fit.edits, (false, false))?;
        // the user's own choice is a step of the user, which an undo takes back
        let user = turn == Turn::Mine;
        let step = (!edits.is_empty()).then(|| {
            let at = edits.last().map_or(0, |e| e.at);
            Step {
                doc: self.id,
                first: EventId {
                    writer: by,
                    seq: self.space.next(by),
                },
                parents: self.version.clone(),
                time_ms: now_ms(),
                kind: StepKind::Typed { continues: false },
                user,
                made: if user {
                    Made::Command(KEEP_MINE.to_owned())
                } else {
                    Made::Disk
                },
                group: None,
                line: self.buffer.line_of_char(at) as u64,
                edits,
                before: Vec::new(),
                after: Vec::new(),
            }
        });
        let staged = StagedDisk {
            step,
            file: fit.file,
            mine: fit.mine,
            now: merged.now,
            git: merged.git,
            turn,
            moved,
            owes: self.owes_record(),
            kept: false,
        };
        let journal = self.journal_of_step().filter(|_| staged.owes);
        Ok(Stage::Take(Box::new(staged), journal))
    }

    /// What git had when `s` takes a text beside unsaved text, on the branch that it had: a text that goes out again when
    /// git says another branch ([`Turn::Back`]).
    fn may_go_back<'a>(&self, s: &'a StagedDisk) -> Option<&'a Git> {
        let same = self.disk == Some(s.now.hash);
        let takes = s.turn == Turn::In && s.mine && !s.moved && !same;
        s.git.as_ref().filter(|_| takes && self.file.is_some())
    }

    fn disk_record(&self, s: &StagedDisk) -> Disk {
        Disk {
            doc: self.id,
            path: self.binding.clone(),
            step: s.step.clone(),
            file: s.now.hash,
            edits: if s.mine { s.file.clone() } else { Vec::new() },
            clean: !s.mine,
            head: s.head().or_else(|| self.head.clone()),
            time_ms: now_ms(),
        }
    }

    /// The end of [`take_in`]: the text comes into the buffer, the file's text and its branch are the new ones, and the
    /// state follows.
    pub fn commit_disk(&mut self, s: StagedDisk) -> villa::Result<()> {
        // of the text as it is before the take
        let may_go_back = self.may_go_back(&s).cloned();
        let choice = s.turn == Turn::Mine;
        let to = s.head().and_then(|h| h.branch.or(h.commit));
        let from = self
            .head
            .as_ref()
            .and_then(|h| h.branch.clone().or_else(|| h.commit.clone()));
        self.history
            .moved(from.as_deref(), to.as_deref(), s.now.hash);
        if let Some(step) = &s.step {
            self.apply_step(step)?;
            if choice {
                self.history.record(step, None, None);
            } else {
                self.history.others(&Delta::of_step(&step.edits));
            }
        }
        self.history.arrived();
        if let Some(step) = &s.step
            && s.owes
        {
            self.version = Version(vec![step.last()]);
            self.last_journaled = Some(step.last());
        }
        self.unkept |= s.owes && !s.kept && self.journal_root.is_some();
        let head = s.head();
        let was = self.disk.zip(self.file.take());
        let was = was.map(|(hash, text)| FileText { text, hash });
        if !s.mine || s.turn == Turn::Back {
            self.chosen = None;
        } else if choice {
            let (step, node) = (s.step.as_ref().map(|s| s.first), self.history.node());
            let of = |file| Chosen::merged(file, self.head.clone(), step, node);
            self.chosen = was.clone().map(of);
        }
        let same = self.disk == Some(s.now.hash);
        let was = was.zip(may_go_back);
        self.before = was.map(|(file, git)| Before {
            file,
            head: self.head.clone(),
            git,
        });
        self.disk = Some(s.now.hash);
        self.file = Some(s.now.text.clone());
        self.head = head.or(self.head.take());
        self.seen = None;
        if s.mine {
            if !same || s.step.is_some() {
                self.saved_node = None;
            }
            if s.turn == Turn::Back {
                self.came.clear();
            } else if let Some(step) = &s.step {
                self.mark(step)?;
            }
            self.transition(DocEvent::TookIn)?;
            return Ok(());
        }
        self.came.clear();
        self.history.saved(s.now.hash);
        self.saved_node = Some(self.history.node());
        if s.owes {
            self.point = self.last_journaled;
        } else {
            // no record says what the next step stands on: its journal will
            self.base = Some((s.now.hash, s.now.text));
        }
        self.transition(DocEvent::Reloaded {
            v: self.last_journaled,
        })?;
        Ok(())
    }

    /// The lines of STEP, which the buffer has now, came in from the disk.
    fn mark(&mut self, step: &Step) -> villa::Result<()> {
        let mut shift = 0isize;
        // the edits go from the last place to the first: the blocks are in the order of the text, and none touches another
        let mut fresh: Vec<(Range<usize>, Came)> = Vec::with_capacity(step.edits.len());
        for e in step.edits.iter().rev() {
            let (del, ins) = (e.del.chars().count(), e.ins.chars().count());
            let at = e.at.saturating_add_signed(shift);
            shift += ins as isize - del as isize;
            let lines = |t: &str| t.split_inclusive('\n').count();
            let block = Came {
                start: self.buffer.anchor(at, Bias::Left),
                end: self.buffer.anchor(at + ins, Bias::Right),
                lines: lines(&e.del).max(lines(&e.ins)),
                gone: e.ins.is_empty(),
            };
            fresh.push((self.rows_of(&block)?, block));
        }
        // a later change of the same lines takes the place of the mark that is there
        let apart = |is: &Range<usize>, rows: &Range<usize>| {
            if is.is_empty() || rows.is_empty() {
                is.end < rows.start || is.start > rows.end
            } else {
                is.end <= rows.start || is.start >= rows.end
            }
        };
        let mut all = Vec::with_capacity(self.came.len() + fresh.len());
        for old in std::mem::take(&mut self.came) {
            let is = self.rows_of(&old)?;
            let near = fresh.partition_point(|(rows, _)| rows.end < is.start);
            let mut near = fresh[near..]
                .iter()
                .take_while(|(rows, _)| rows.start <= is.end);
            if near.all(|(rows, _)| apart(&is, rows)) {
                all.push((is, old));
            }
        }
        all.append(&mut fresh);
        all.sort_by_key(|(rows, _)| (rows.start, rows.end));
        self.came = all.into_iter().map(|(_, block)| block).collect();
        Ok(())
    }

    fn rows_of(&self, c: &Came) -> villa::Result<Range<usize>> {
        let (start, end) = (self.buffer.resolve(&c.start)?, self.buffer.resolve(&c.end)?);
        let first = self.buffer.line_of_char(start);
        if c.gone || end <= start {
            return Ok(first..first);
        }
        // the end is the start of the line after the block, or the end of the text
        Ok(first..self.buffer.line_of_char(end - 1) + 1)
    }

    fn came_of(&self, c: &Came) -> Option<CameLines> {
        Some(CameLines {
            rows: self.rows_of(c).ok()?,
            lines: c.lines,
        })
    }

    /// The blocks of `came` that have a line of ROWS or stand at its edge: the blocks are in the order of the text, so only
    /// those near ROWS are looked at.
    fn came_near(&self, rows: &Range<usize>) -> Range<usize> {
        let is = |c: &Came| self.rows_of(c).unwrap_or(0..0);
        let first = self.came.partition_point(|c| is(c).end < rows.start);
        let near = self.came[first..].partition_point(|c| is(c).start <= rows.end);
        first..first + near
    }

    /// The lines that came in from the disk beside the unsaved text and that the user has not been to yet, in the order
    /// of the text.
    pub fn came_lines(&self) -> Vec<CameLines> {
        self.came.iter().filter_map(|c| self.came_of(c)).collect()
    }

    /// [`Document::came_lines`] at the lines ROWS: a picture of a part of the text asks for no more.
    pub fn came_at(&self, rows: Range<usize>) -> Vec<CameLines> {
        let near = self.came_near(&rows);
        let blocks = self.came[near].iter();
        blocks.filter_map(|c| self.came_of(c)).collect()
    }

    /// About MOST of [`Document::came_lines`], from the whole text: what a scroll bar has room for.
    pub fn came_some(&self, most: usize) -> Vec<CameLines> {
        let step = self.came.len().div_ceil(most.max(1)).max(1);
        let blocks = self.came.iter().step_by(step);
        blocks.filter_map(|c| self.came_of(c)).collect()
    }

    /// How many lines came in from the disk that the user has not been to yet: those that went away count.
    pub fn came_count(&self) -> usize {
        self.came.iter().map(|c| c.lines).sum()
    }

    /// The user's main cursor is on the line ROW now: the block that came in there needs no mark any more. Whether one went.
    pub fn went_to(&mut self, row: usize) -> bool {
        let near = self.came_near(&(row..row + 1));
        let there = |c: &Came| {
            let rows = self.rows_of(c).unwrap_or(0..0);
            // where lines went away, the line before them and the one after are its place
            rows.contains(&row) || rows.is_empty() && (row == rows.start || row + 1 == rows.start)
        };
        let goes: Vec<usize> = near.filter(|i| there(&self.came[*i])).collect();
        for i in goes.iter().rev() {
            self.came.remove(*i);
        }
        !goes.is_empty()
    }

    /// [`Document::went_to`] for the line that holds the char AT.
    pub fn went_to_char(&mut self, at: usize) -> bool {
        if self.came.is_empty() {
            return false;
        }
        let at = at.min(self.buffer.len_chars());
        self.went_to(self.buffer.line_of_char(at))
    }

    /// Whether the text is the file's, char for char.
    pub(super) fn has_file_text(&self) -> bool {
        let same_length = |f: &Rope| f.len() == self.buffer.rope().len();
        self.file.as_ref().is_some_and(same_length)
            && self.disk == Some(content_hash_of(self.buffer.rope().chunks()))
    }
}
