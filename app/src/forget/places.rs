//! Where a text is on this computer, and the delete at the places that the user selected: the parts that wait for the disk.
//! Both run on a thread of their own. A place that cannot be read or cleaned is named, never left out.

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hulda::Secret;
use runstav::methods::history::ForgottenText;
use skra::history::History;
use skra::{Aside, DocId, Journal, KeptId, KeptText};

use crate::clipboard::rows::date;
use crate::parts::plural;
use crate::strip::name_of;

/// A file above this is not looked through, and its row says so.
const FILE_MOST: u64 = 256 << 20;
/// How many lines of a file a row names.
const LINES: usize = 3;

/// One place that has the text, or that can have it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum Place {
    Clipboard,
    /// The older changes of a file: its packs, its journal and its undo steps.
    History(PathBuf),
    /// The part of an unsaved text that was set aside in the journal of a file.
    Aside(PathBuf),
    /// The records that the hub has of the document with this id.
    Hub(String),
    /// The copies and the replaced lines that an undo of an agent's work keeps of this file.
    Copies(String),
    /// A message to an agent that is not sent: the journal of its draft.
    Draft(DocId),
    /// The folder of the journal of a message that cannot be read.
    DamagedDraft(PathBuf),
    /// The folder of a journal that cannot be read.
    Damaged(PathBuf),
    /// A text in the list of kept texts.
    Kept(KeptId),
    /// A copy that a save kept of the text of another program.
    Replaced {
        file: PathBuf,
        kept: PathBuf,
    },
    /// What drgnx put aside before an update: a folder that goes only as a whole.
    Set(PathBuf),
    Unsaved(PathBuf),
    File(PathBuf),
    Commit(String),
    Session(String),
    /// It was not looked at.
    Unread(PathBuf),
    /// What the hub has and does not delete now.
    HubKeeps,
}

impl Place {
    /// Whether drgnx deletes the text there when the user selects it.
    pub fn can(&self) -> bool {
        matches!(
            self,
            Place::Clipboard
                | Place::History(_)
                | Place::Aside(_)
                | Place::Hub(_)
                | Place::Copies(_)
                | Place::Draft(_)
                | Place::DamagedDraft(_)
                | Place::Damaged(_)
                | Place::Kept(_)
                | Place::Replaced { .. }
        )
    }

    /// Whether more goes there than the text that the user looks for: a whole text, or a whole history.
    pub fn goes_whole(&self) -> bool {
        matches!(
            self,
            Place::Aside(_)
                | Place::Copies(_)
                | Place::Draft(_)
                | Place::DamagedDraft(_)
                | Place::Damaged(_)
                | Place::Kept(_)
                | Place::Replaced { .. }
        )
    }

    /// Whether it is selected at first. What goes only as a whole is not: the user can still want the rest of it.
    pub fn on(&self) -> bool {
        self.can() && !self.goes_whole()
    }

    /// Its place in the list: what drgnx cleans, then where the text stays, and what goes only as a whole at the end.
    pub fn rank(&self) -> usize {
        match self {
            Place::Clipboard => 0,
            Place::Hub(_) => 2,
            p if p.can() => 1,
            Place::Unsaved(_) => 3,
            Place::File(_) => 4,
            Place::Set(_) => 6,
            _ => 5,
        }
    }
}

/// A place, in words. NAME is the name of what is there, WORDS stand at the right.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct Found {
    pub place: Place,
    pub icon: &'static str,
    pub name: String,
    pub words: String,
    /// What the row offers beside a delete of the text (empty: nothing).
    pub link: String,
    pub on: bool,
}

impl Found {
    pub fn new(place: Place, icon: &'static str, name: impl Into<String>, words: String) -> Found {
        Found {
            on: place.on(),
            place,
            icon,
            name: name.into(),
            words,
            link: String::new(),
        }
    }
}

/// The text of an open file, as it is now.
pub(super) struct Open {
    pub doc: DocId,
    pub path: PathBuf,
    pub unsaved: bool,
    pub text: Box<dyn FnOnce() -> villa::Result<Vec<u8>> + Send>,
}

/// What a look and a delete need: the text, and where drgnx keeps things.
#[derive(Clone)]
pub(super) struct Stores {
    pub text: Arc<Secret<String>>,
    pub docs: mynd::DocStore,
    pub history: Option<History>,
    /// The folder of the journals and of the kept texts.
    pub journals: Option<PathBuf>,
    /// The folder of what drgnx put aside before an update.
    pub backups: Option<PathBuf>,
    /// The file that the user took the text from.
    pub from: Option<PathBuf>,
    /// The messages of open fields that have the text: their journals can be behind.
    pub drafts: Vec<DocId>,
}

/// What a look at the disk found.
#[derive(Default)]
pub(super) struct Local {
    pub found: Vec<Found>,
    /// The files that have or had the text: their commits are looked at too.
    pub files: BTreeSet<PathBuf>,
}

/// The names of files: with the folder where two of them have one name.
struct Names(BTreeMap<PathBuf, String>);

impl Names {
    fn of(paths: &BTreeSet<PathBuf>) -> Names {
        let same = |name: &str| paths.iter().filter(|p| name_of(p) == name).count() > 1;
        let names = paths.iter().map(|p| {
            let name = name_of(p);
            let folder = p.parent().map(name_of).filter(|_| same(&name));
            let name = folder.map_or(name.clone(), |f| format!("{f}/{name}"));
            (p.clone(), name)
        });
        Names(names.collect())
    }

    fn get(&self, path: &Path) -> String {
        let known = self.0.get(path);
        known.cloned().unwrap_or_else(|| name_of(path))
    }
}

/// The text of BYTES with the line ends that a text in the editor has.
fn as_text(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    if text.contains('\r') {
        text.replace("\r\n", "\n")
    } else {
        text.into_owned()
    }
}

/// What is at the right of a place that does not go in parts: more goes there than the text that the user looks for.
pub(super) const WHOLE_TEXT: &str = "the whole text goes";
pub(super) const WHOLE_HISTORY: &str = "the whole history goes";
pub(super) const WHOLE_COPY: &str = "the whole copy goes";

/// The names of such places. What they are stands before the name OF the file, which alone is cut in a narrow row.
pub(super) fn aside_name(of: &str) -> String {
    format!("Set-aside text of {of}")
}

pub(super) fn damaged_name(of: Option<&str>) -> String {
    match of {
        Some(of) => format!("Damaged history of {of}"),
        None => "Damaged history".to_owned(),
    }
}

pub(super) fn copy_name(of: &str) -> String {
    format!("Copy from before a save: {of}")
}

/// The lines where NEEDLE begins in TEXT, from 1, each one time.
fn lines_with(text: &str, needle: &str) -> Vec<usize> {
    let mut out: Vec<usize> = Vec::new();
    let (mut line, mut from) = (1, 0);
    for (at, _) in text.match_indices(needle) {
        line += text[from..at].matches('\n').count();
        from = at;
        if out.last() != Some(&line) {
            out.push(line);
        }
    }
    out
}

/// The lines LINES in words: `line 12`, `lines 12, 40 and 9 more`.
fn line_words(lines: &[usize]) -> String {
    let first: Vec<String> = lines.iter().take(LINES).map(usize::to_string).collect();
    let first = first.join(", ");
    match lines.len() {
        1 => format!("line {first}"),
        n if n <= LINES => format!("lines {first}"),
        n => format!("lines {first} and {} more", n - LINES),
    }
}

impl Stores {
    fn text(&self) -> &str {
        self.text.expose()
    }

    /// Every place of this computer that has the text, but the hub and the clipboard. OPEN are the open files.
    pub fn look(&self, b: &saman::Blocking, open: Vec<Open>) -> Local {
        let text = self.text();
        // the changes that each file has the text in
        let mut changes: BTreeMap<PathBuf, usize> = BTreeMap::new();
        let mut aside = BTreeSet::new();
        let mut damaged = Vec::new();
        let mut unread: Vec<PathBuf> = Vec::new();
        if let Some(history) = &self.history {
            if let Err(e) = history.caught_up(b) {
                tracing::warn!("the newest changes are not in the history yet: {e}");
            }
            let places = history.find_text(b, text);
            for f in places.files {
                if f.changes > 0 || f.journal {
                    changes.insert(f.path.clone(), f.changes);
                }
                if f.aside {
                    aside.insert(f.path);
                }
            }
            damaged = places.damaged;
            unread.extend(places.unread.into_iter().map(|(path, _)| path));
        }
        let mut unsaved = BTreeSet::new();
        let mut files: BTreeSet<PathBuf> = self.from.iter().cloned().collect();
        for f in open {
            // a text that is closed meanwhile has no undo steps
            let undo = self.docs.undo_has(f.doc, text).unwrap_or(false);
            if undo {
                changes.entry(f.path.clone()).or_default();
            }
            if f.unsaved {
                match (f.text)() {
                    Ok(bytes) if as_text(&bytes).contains(text) => {
                        // the journal has it only because it starts with the whole text that is not saved, and that
                        // has a row of its own
                        if !undo && changes.get(&f.path) == Some(&0) {
                            changes.remove(&f.path);
                        }
                        unsaved.insert(f.path.clone());
                    }
                    Ok(_) => {}
                    Err(e) => {
                        tracing::warn!("an open text was not looked through: {e}");
                        unread.push(f.path.clone());
                    }
                }
            }
            files.insert(f.path);
        }
        files.extend(changes.keys().chain(&aside).cloned());
        let kept = self
            .journals
            .as_deref()
            .map(|root| KeptText::with_text(b, root, text));
        let kept = match kept {
            Some(Ok(kept)) => kept,
            Some(Err(e)) => {
                tracing::warn!("the kept texts were not read: {e}");
                unread.extend(self.journals.clone());
                Default::default()
            }
            None => Default::default(),
        };
        files.extend(kept.texts.iter().map(|(_, head)| head.path.clone()));
        unread.extend(kept.unread.into_iter().map(|(path, _)| path));
        let mut lines = Vec::new();
        let mut replaced = Vec::new();
        for file in &files {
            match eitri::read_file(b, file, FILE_MOST) {
                Ok(bytes) => {
                    let at = lines_with(&as_text(&bytes), text);
                    if !at.is_empty() {
                        lines.push((file.clone(), at));
                    }
                }
                // a file that is gone has no text
                Err(e) if eitri::fs::present(b, file) => {
                    tracing::debug!("a file was not looked through: {e}");
                    unread.push(file.clone());
                }
                Err(_) => {}
            }
            match eitri::safe::kept_with(file, text) {
                Ok(kept) => replaced.extend(kept.into_iter().map(|k| (file.clone(), k))),
                Err(e) => {
                    tracing::debug!("the copies of a save were not looked through: {e}");
                    unread.push(file.clone());
                }
            }
        }

        let names = Names::of(&files);
        let mut found = Vec::new();
        for (path, n) in changes {
            let name = format!("History of {}", names.get(&path));
            let words = plural(n.max(1), "change");
            found.push(Found::new(Place::History(path), "history", name, words));
        }
        for path in aside {
            let name = aside_name(&names.get(&path));
            let words = WHOLE_TEXT.into();
            found.push(Found::new(Place::Aside(path), "history", name, words));
        }
        for d in damaged {
            let name = damaged_name(d.path.as_deref().map(|p| names.get(p)).as_deref());
            let words = WHOLE_HISTORY.into();
            found.push(Found::new(Place::Damaged(d.folder), "history", name, words));
        }
        for (id, head) in kept.texts {
            let name = format!("Kept text of {}", names.get(&head.path));
            let words = format!("{WHOLE_TEXT}, {}", plural(head.lines as usize, "line"));
            found.push(Found::new(Place::Kept(id), "file-text", name, words));
        }
        for (file, kept) in replaced {
            let name = copy_name(&names.get(&file));
            let words = WHOLE_COPY.into();
            found.push(Found::new(
                Place::Replaced { file, kept },
                "file-text",
                name,
                words,
            ));
        }
        for path in unsaved {
            let name = format!("Unsaved text of {}", names.get(&path));
            let words = "delete it in the window".into();
            found.push(Found::new(Place::Unsaved(path), "file-code", name, words));
        }
        for (path, at) in lines {
            let name = format!("The file {}, {}", names.get(&path), line_words(&at));
            let words = "delete it in the file".into();
            found.push(Found::new(Place::File(path), "file-code", name, words));
        }
        unread.sort();
        unread.dedup();
        for path in unread {
            let name = names.get(&path);
            let words = "drgnx could not look there".into();
            found.push(Found::new(Place::Unread(path), "file-text", name, words));
        }
        found.extend(self.sets(b));
        found.extend(self.messages(b));
        Local { found, files }
    }

    /// The messages to agents that are not sent and have the text.
    fn messages(&self, b: &saman::Blocking) -> Vec<Found> {
        let Some(files) = &self.journals else {
            return Vec::new();
        };
        let root = runstav::paths::draft_journals_by(files);
        let places = skra::history::journals_with(b, &root, self.text());
        let mut docs: Vec<DocId> = self.drafts.clone();
        docs.extend(places.docs);
        docs.sort();
        docs.dedup();
        let message = |place| {
            let name = "A message that is not sent or committed";
            Found::new(place, "bot", name, "the whole message goes".to_owned())
        };
        let mut found: Vec<Found> = docs.into_iter().map(|d| message(Place::Draft(d))).collect();
        found.extend(
            places
                .damaged
                .into_iter()
                .map(|d| message(Place::DamagedDraft(d))),
        );
        for path in places.unread {
            let words = "drgnx could not look there".into();
            let name = "A message that is not sent or committed";
            found.push(Found::new(Place::Unread(path), "bot", name, words));
        }
        found
    }

    /// What drgnx put aside before an update. It is in the format of an older drgnx, so nobody looks into it.
    fn sets(&self, b: &saman::Blocking) -> Vec<Found> {
        let Some(root) = &self.backups else {
            return Vec::new();
        };
        let Ok(entries) = eitri::fs::read_dir(b, root) else {
            return Vec::new();
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        let is_set = |p: &&PathBuf| name_of(p).starts_with("pre-");
        let many = paths.iter().filter(is_set).count() > 1;
        let today = stund::local(crate::edit::now_ms() / 1000).day;
        let day_of = |path: &Path| {
            let made = eitri::fs::metadata(b, path).ok()?.mtime();
            Some(date(stund::local(u64::try_from(made).ok()?).day, today))
        };
        let mut out = Vec::new();
        for path in paths {
            let name = name_of(&path);
            let (title, words, link) = if name.starts_with("pre-") {
                // the name of its folder says nothing to the user
                let title = match day_of(&path).filter(|_| many) {
                    Some(day) => format!("Backups that drgnx made before an update, {day}"),
                    None => "Backups that drgnx made before an update".to_owned(),
                };
                (title, plural(1, "set"), "Delete the whole set")
            } else if name == "replaced" {
                let files = eitri::fs::read_dir(b, &path).map_or(0, |all| all.count());
                if files == 0 {
                    continue;
                }
                let title = "Stores that an update replaced".to_owned();
                (title, plural(files, "store"), "Delete them all")
            } else {
                continue;
            };
            let mut set = Found::new(Place::Set(path), "package", title, words);
            set.link = link.to_owned();
            out.push(set);
        }
        out
    }

    /// The text goes at the places CHOSEN, but in the hub and on the clipboard. OPEN are the open files. The places where it
    /// did not go.
    pub fn delete(
        &self,
        b: &saman::Blocking,
        chosen: &[Place],
        open: &BTreeMap<PathBuf, DocId>,
    ) -> Vec<Place> {
        let mut failed = Vec::new();
        let mut fails = |of: Vec<Place>, e: &dyn std::fmt::Display| {
            tracing::warn!("a text was not deleted: {e}");
            failed.extend(of);
        };
        self.delete_changes(b, chosen, open, &mut fails);
        for place in chosen {
            let done = match (place, &self.journals) {
                (Place::Damaged(folder), Some(root)) => Journal::remove_damaged(b, root, folder),
                (Place::DamagedDraft(folder), Some(files)) => {
                    let root = runstav::paths::draft_journals_by(files);
                    Journal::remove_damaged(b, &root, folder)
                }
                (Place::Draft(doc), Some(files)) => {
                    let root = runstav::paths::draft_journals_by(files);
                    match Journal::forget_left(b, &root, *doc, &|_| Ok(true), &|_| true) {
                        Ok(true) => Ok(()),
                        Ok(false) => Err(villa::Error::conflict("a message is still open")),
                        Err(e) => Err(e),
                    }
                }
                (Place::Kept(id), Some(root)) => KeptText::delete(b, root, id),
                (Place::Replaced { file, kept }, _) => {
                    eitri::safe::remove_kept(b, file, kept).map_err(Into::into)
                }
                _ => continue,
            };
            if let Err(e) = done {
                fails(vec![place.clone()], &e);
            }
        }
        failed
    }

    /// The changes of the chosen files lose the text: the history takes what their journals have, then the packs are
    /// cleaned, then the undo steps. One owner after the other, so that none gives the text back to the one before.
    fn delete_changes(
        &self,
        b: &saman::Blocking,
        chosen: &[Place],
        open: &BTreeMap<PathBuf, DocId>,
        fails: &mut impl FnMut(Vec<Place>, &dyn std::fmt::Display),
    ) {
        let text = self.text();
        let of = |p: &Place| match p {
            Place::History(path) => Some((path.clone(), false)),
            Place::Aside(path) => Some((path.clone(), true)),
            _ => None,
        };
        // each file, with whether its part that was set aside goes, and whether its changes do
        let mut files: BTreeMap<PathBuf, (bool, bool)> = BTreeMap::new();
        for (path, aside) in chosen.iter().filter_map(of) {
            let file = files.entry(path).or_default();
            file.0 |= aside;
            file.1 |= !aside;
        }
        if files.is_empty() {
            return;
        }
        let history_of = |path: &PathBuf| Place::History(path.clone());
        // the undo of a file goes on into these
        let before = self.history.as_ref().map(|h| h.find_text(b, text));
        let before = before.map(|p| p.files).unwrap_or_default();
        for (path, (goes, _)) in &files {
            let aside = if *goes { Aside::Goes } else { Aside::Stays };
            let done = match (open.get(path), &self.journals) {
                (Some(doc), _) => self.docs.hand_over(b, *doc, aside),
                (None, Some(root)) => skjal::hand_over_closed(b, root, path, aside),
                (None, None) => Ok(true),
            };
            match done {
                // what is left there is unsaved text, and the next look names it
                Ok(true) => {}
                Ok(false) => tracing::info!("a journal keeps a part of its text"),
                Err(e) => fails(vec![history_of(path), Place::Aside(path.clone())], &e),
            }
        }
        let clean = files.iter().filter(|(_, (_, changes))| *changes);
        let clean: Vec<PathBuf> = clean.map(|(path, _)| path.clone()).collect();
        if let Some(history) = self.history.as_ref().filter(|_| !clean.is_empty()) {
            if let Err(e) = history.caught_up(b) {
                fails(clean.iter().map(history_of).collect(), &e);
            }
            for (path, why) in history.forget_text_in(b, text, &clean).failed {
                fails(vec![Place::History(path)], &why);
            }
        }
        for path in &clean {
            let Some(doc) = open.get(path) else {
                continue;
            };
            let older = before.iter().any(|f| f.path == *path && f.changes > 0);
            if let Err(e) = self.docs.forget_undo(b, *doc, text, older) {
                fails(vec![history_of(path)], &e);
            }
        }
    }
}

/// The rows of what the hub TOLD; none: it did not answer.
pub(super) fn hub_rows(told: Option<ForgottenText>) -> Vec<Found> {
    let Some(told) = told else {
        let words = "drgnx could not look there".into();
        return vec![Found::new(Place::HubKeeps, "shield", "The hub", words)];
    };
    let mut out = Vec::new();
    for path in told.copies {
        let name = format!("Copy before an undo of {}", name_of(Path::new(&path)));
        let words = WHOLE_COPY.into();
        out.push(Found::new(Place::Copies(path), "history", name, words));
    }
    for f in told.files {
        let of = f.path.as_deref().map(|p| name_of(Path::new(p)));
        let of = of.unwrap_or_else(|| "a file with no name".to_owned());
        if f.records > 0 {
            let n = usize::try_from(f.records).unwrap_or(usize::MAX);
            let words = format!("{} of {of}", plural(n, "record"));
            out.push(Found::new(
                Place::Hub(f.id.clone()),
                "shield",
                "The hub",
                words,
            ));
        }
        if f.live {
            // it goes from the hub when the file has it no more
            let name = format!("The hub, for the text that {of} has now");
            let words = "delete it in the file".into();
            out.push(Found::new(Place::HubKeeps, "shield", name, words));
        }
    }
    for sha in told.commits.into_iter().map(|c| c.sha) {
        let short: String = sha.chars().take(7).collect();
        let known = |f: &Found| f.place == Place::Commit(sha.clone());
        if !out.iter().any(known) {
            let name = format!("Commit {short}");
            let words = "git keeps it".into();
            out.push(Found::new(
                Place::Commit(sha),
                "git-commit-horizontal",
                name,
                words,
            ));
        }
    }
    for session in told.snapshots {
        let name = format!("Work of an agent, session {session}");
        let words = "its steps and messages keep it".into();
        out.push(Found::new(Place::Session(session), "bot", name, words));
    }
    out
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (D).

    use super::*;

    // Proves: a place where more goes than the text that the user looks for is not selected at first: what was set aside is
    // nowhere else.
    #[test]
    fn what_goes_as_a_whole_is_not_selected_at_first() {
        let path = || PathBuf::from("/p/a.txt");
        let copy = Place::Replaced {
            file: path(),
            kept: path(),
        };
        for whole in [Place::Aside(path()), Place::Damaged(path()), copy] {
            assert!(
                whole.can() && whole.goes_whole() && !whole.on(),
                "{whole:?}"
            );
        }
        for part in [
            Place::Clipboard,
            Place::History(path()),
            Place::Hub(String::new()),
        ] {
            assert!(part.on() && !part.goes_whole(), "{part:?}");
        }
    }
}
