//! The deny list for the many names of one question, without a look at the disk for each name.
//!
//! [`DenyList::check`] stays the one rule. A [`Sieve`] only ever says "the check allows this path" or "ask the check".
//! [`Sieve::clears`] says the first only when all of this holds: the folder of the path is named by its real name and the check allows a name there that nothing of the list
//! knows; the path is a plain file in that folder (it is there and it is no link); and no entry, session folder, listed
//! checkout or hidden-file name says anything of its name. Else the caller asks the check. What it knows of a folder is
//! worked out once, and it lives as long as the question that made the sieve: nothing is kept between two questions.
//!
//! A sieve for text ([`Sieve::default`]) also looks at the file: one with a second name that is a listed file, or may be
//! one, is not cleared (`second`). That look is before the file is opened: a program that can write the folder can put a
//! second name in its place in between. A sieve for names alone ([`Sieve::names_only`]) does not look.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::second::Second;
use super::{DenyList, EntryKind, Verdict, fold, wildcard, worktrees};
use crate::hidden;

/// A name that no entry means: the check of a folder is asked with it.
const PROBE: &str = "\u{1}";

/// The plain files of a folder whose ordinary names the check allows; none: each name there is asked of the check.
type Folder = Arc<Option<HashSet<OsString>>>;

/// What one question knows of its list and of the folders it looked into.
#[derive(Default)]
pub struct Sieve {
    work: Mutex<Option<Arc<Work>>>,
    names_only: bool,
}

/// One list, worked out.
struct Work {
    list: Arc<DenyList>,
    /// The last part, folded, of each path that an entry, a folder of sessions or a listed checkout can end with.
    names: HashSet<OsString>,
    /// The patterns of the glob entries.
    patterns: Vec<String>,
    folders: Mutex<HashMap<PathBuf, Folder>>,
    second: Second,
}

impl Sieve {
    /// The sieve of a question that gives out names and no text.
    pub fn names_only() -> Sieve {
        Sieve {
            names_only: true,
            ..Sieve::default()
        }
    }

    /// [`DenyList::check`] of LIST for AT, with what the question already knows.
    pub fn check(&self, b: &saman::Blocking, list: &Arc<DenyList>, at: &Path) -> Verdict {
        if list.user.is_empty() {
            return list.check(b, at);
        }
        list.check_with(b, at, &self.work(b, list).second)
    }

    /// Whether AT is, or may be, a listed file under a second name: its own name need not be near any entry.
    pub fn second_name(&self, b: &saman::Blocking, list: &Arc<DenyList>, at: &Path) -> bool {
        !list.user.is_empty() && self.work(b, list).second.why(b, &list.user, at).is_some()
    }

    /// True only when [`DenyList::check`] of LIST allows AT. False says nothing: ask the check.
    pub fn clears(&self, b: &saman::Blocking, list: &Arc<DenyList>, at: &Path) -> bool {
        // with no entry the check itself costs little
        if list.user.is_empty() {
            return false;
        }
        let (Some(dir), Some(name)) = (at.parent(), at.file_name()) else {
            return false;
        };
        let work = self.work(b, list);
        let folded = fold(Path::new(name));
        if work.names.contains(folded.as_os_str()) {
            return false;
        }
        let text = folded.to_string_lossy();
        if work.patterns.iter().any(|p| wildcard(p, &text)) || hidden::file_of(at).is_some() {
            return false;
        }
        work.folder(b, dir)
            .as_ref()
            .as_ref()
            .is_some_and(|plain| plain.contains(name))
            && (self.names_only || work.second.why(b, &list.user, at).is_none())
    }

    /// The work for LIST: the one of the last call, or a new one when the list changed.
    fn work(&self, b: &saman::Blocking, list: &Arc<DenyList>) -> Arc<Work> {
        let last = saman::lock(&self.work).clone();
        if let Some(work) = last.filter(|w| Arc::ptr_eq(&w.list, list)) {
            return work;
        }
        let work = Arc::new(Work::of(b, list));
        *saman::lock(&self.work) = Some(work.clone());
        work
    }
}

impl Work {
    fn of(b: &saman::Blocking, list: &Arc<DenyList>) -> Work {
        let mut names = HashSet::new();
        let mut patterns = Vec::new();
        let mut name = |path: &Path| {
            if let Some(last) = fold(path).file_name() {
                names.insert(last.to_os_string());
            }
        };
        for entry in &list.user {
            if entry.kind == EntryKind::Glob {
                // as the name stands, and as the list compares it
                for path in [entry.path.as_path(), &*fold(&entry.path)] {
                    patterns.extend(path.file_name().map(|n| n.to_string_lossy().into_owned()));
                }
            } else {
                name(&entry.path);
            }
        }
        for path in [&list.org, &list.board, &list.notes] {
            name(path);
        }
        for path in &list.sessions {
            name(path);
        }
        for top in worktrees::listed_of_folders(b, &list.user) {
            name(&top);
        }
        patterns.sort();
        patterns.dedup();
        Work {
            list: list.clone(),
            names,
            patterns,
            folders: Mutex::default(),
            second: Second::default(),
        }
    }

    /// What is known of the folder DIR; the disk is asked the first time.
    fn folder(&self, b: &saman::Blocking, dir: &Path) -> Folder {
        let known = saman::lock(&self.folders).get(dir).cloned();
        if let Some(known) = known {
            return known;
        }
        let found = Arc::new(self.look(b, dir));
        saman::lock(&self.folders).insert(dir.to_path_buf(), found.clone());
        found
    }

    fn look(&self, b: &saman::Blocking, dir: &Path) -> Option<HashSet<OsString>> {
        // a link in the folder's name: the check judges what it leads to, for each name
        if eitri::fs::canonicalize(b, dir).ok()?.as_os_str() != OsStr::new(dir) {
            return None;
        }
        if self.list.check(b, &dir.join(PROBE)) != Verdict::Allowed {
            return None;
        }
        let entries = eitri::fs::read_dir(b, dir).ok()?;
        Some(
            entries
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                .map(|e| e.file_name())
                .collect(),
        )
    }
}
