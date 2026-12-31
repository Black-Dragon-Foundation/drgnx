//! The files whose text is not saved (docs/develop/text-pane.md): the marks they have, and what the end of a window and a
//! start say of them. Nothing asks the user: the text is in the journals, and it is there again.
//!
//! The truth is the state of each open text ([`is_unsaved`]). A file that no tab has shown since the start has no text
//! here: its journal says that it has some, which [`Unsaved`] keeps until the file is read.
//!
//! When a journal cannot be written, the typing goes on and only a crash would lose it: the status bar and a notice say
//! so for as long as it lasts ([`App::say_trouble`]).

use runstav::path_text;
use serde_json::json;
use skjal::{DocState, Kept, Unread, WhyUnread};
use skra::Trouble;
use smidja::{How, OpenOpts, Origin, Ref, WinId, WorkbenchRead};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tidindi::{Action, DedupTag, Level, Life, Notice};

use crate::frame::{App, Changed, WindowAct};
use crate::link::Msg;

/// How long the editor waits for a save at its end when no window is left to say so: the disk of the file may be gone,
/// and nothing tells that. The text is in the journal.
const SAVE_ENDS: Duration = Duration::from_secs(5);

bod::command! {
    id: "file.open-unsaved",
    title: "Open the files that are not saved",
    doc: "Open a tab for each file whose text is not saved and that no window shows.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::File, 3, 1).short("Show unsaved files"),
    handler: |_cx, _args| Ok(json!({ "file": "open-unsaved" })),
}

/// What the journals say, beside the texts that are open.
#[derive(Default)]
pub(crate) struct Unsaved {
    /// The folder of the journals, one for each file; none in an app that keeps no text.
    pub journals: Option<PathBuf>,
    /// The project's files whose journal has text that is not saved, and that were not read since.
    kept: BTreeSet<PathBuf>,
    /// The files of the start that wait for a window.
    waiting: Vec<PathBuf>,
    /// Why some text that is not saved is only in memory, as the user was told last ([`App::say_trouble`]).
    trouble: Option<Trouble>,
    /// A trouble that a picture makes up.
    made: Option<Trouble>,
    /// The last window, which closes when the saves have ended.
    closing: Option<u64>,
    /// The first project of this run: its text is of the last time.
    starts: Option<PathBuf>,
}

impl Unsaved {
    /// The file PATH was read: its text says from now on whether it is saved.
    pub(crate) fn has_text(&mut self, path: &Path) {
        self.kept.remove(path);
    }

    /// What the status bar says while text that is not saved is only in memory; empty: it is kept.
    pub(crate) fn not_kept(&self) -> String {
        match self.trouble {
            Some(_) => "Your unsaved text is not protected".to_owned(),
            None => String::new(),
        }
    }
}

/// The notice for the journal U, which cannot be read and stays where it is: its path is the last line, and a button copies
/// it.
pub(crate) fn unread(u: &Unread) -> Notice {
    let name = u.path.as_deref().and_then(Path::file_name);
    let of = name.map_or_else(
        || "a file".to_owned(),
        |name| name.to_string_lossy().into_owned(),
    );
    let why = match &u.why {
        WhyUnread::Damaged => format!("The safety copy of {of} is damaged."),
        WhyUnread::OtherVersion => {
            format!("A different version of drgnx made the safety copy of {of}.")
        }
        WhyUnread::Failed(e) => format!("The safety copy of {of} cannot be read: {e}."),
    };
    let key = u.path.as_ref().unwrap_or(&u.folder);
    Notice {
        source: "editor".into(),
        level: Level::Error,
        title: "Unsaved text cannot be read".to_owned(),
        text: format!("{why} It is kept in:\n{}", u.folder.display()),
        actions: vec![Action {
            id: crate::models::notices::COPY_PATH.to_owned(),
            label: "Copy the path".to_owned(),
        }],
        key: Some(DedupTag(format!("unread:{}", path_text::encode(key)))),
        ..Notice::default()
    }
}

/// Whether a text in state S has something that its file does not have.
pub(crate) fn is_unsaved(s: &DocState) -> bool {
    match s {
        DocState::Dirty { .. } => true,
        DocState::Saving { since, edited, .. } => since.is_some() || edited.is_some(),
        DocState::Conflicted { since, .. } => since.is_some(),
        DocState::Opening { .. }
        | DocState::Clean { .. }
        | DocState::ReadOnly { .. }
        | DocState::Closed { .. } => false,
    }
}

/// `1 file is not saved`, `2 files are not saved`.
fn count_words(n: usize) -> String {
    match n {
        1 => "1 file is not saved".to_owned(),
        n => format!("{n} files are not saved"),
    }
}

impl App {
    /// The files whose text is not saved.
    pub(crate) fn unsaved_paths(&mut self) -> BTreeSet<PathBuf> {
        let mut all: BTreeSet<PathBuf> = self.unsaved_texts().into_iter().collect();
        all.extend(self.unsaved.kept.iter().cloned());
        all
    }

    /// The texts that are not saved are kept under the streams folder STREAMS from now on. The numbers that the journals
    /// hold are read off this thread: the edits of this run have a writer of their own, so no key waits for the read.
    pub(crate) fn keep_texts_in(&mut self, streams: &Path) {
        let root = runstav::paths::file_journals_in(streams);
        let space = self.docs.documents().store().seq_space();
        let seed = space.seed_later(&root);
        self.io.run("app:journals", move |b| seed.read(b));
        let post = self.post.clone();
        space.on_trouble(Arc::new(move || post.send(Msg::Trouble)));
        self.unsaved.journals = Some(root);
    }

    /// A project opened: the journals are read off this thread for its files that have text from the last time
    /// ([`Msg::Unsaved`]).
    pub(crate) fn scan_unsaved(&mut self, root: &Path) {
        if self.first_project() {
            self.unsaved.starts = Some(root.to_path_buf());
        }
        let Some(journals) = self.unsaved.journals.clone() else {
            return;
        };
        let root = root.to_path_buf();
        let post = self.post.clone();
        self.io.run("app:unsaved", move |b| {
            let mut found = skjal::unsaved_files(b, &journals)?;
            found.files.retain(|p| p.starts_with(&root));
            // a journal that does not say its file is named too: it may be of this project
            found
                .unread
                .retain(|u| u.path.as_ref().is_none_or(|p| p.starts_with(&root)));
            if found != Kept::default() {
                post.send(Msg::Unsaved { root, found });
            }
            Ok(())
        });
    }

    /// The journals have text of files of the project ROOT that is not saved (FOUND): the files have their marks, one
    /// notice says so, and their tabs come. A journal that cannot be read has a notice of its own. Whether something shows.
    pub(crate) fn unsaved_found(&mut self, root: &Path, found: &Kept) -> bool {
        self.journals_left(found.saved.iter().cloned());
        if !self.open_projects.roots().any(|held| held == root) {
            return false;
        }
        for u in &found.unread {
            self.notices.post(unread(u));
        }
        let files = &found.files;
        // a file that was typed in since the start is not one of the last time
        let back: Vec<PathBuf> = files
            .iter()
            .filter(|p| self.text_came_back(p) != Some(false))
            .cloned()
            .collect();
        if back.is_empty() {
            return !found.unread.is_empty();
        }
        let unread: Vec<PathBuf> = back
            .iter()
            .filter(|p| self.text_came_back(p).is_none())
            .cloned()
            .collect();
        self.unsaved.kept.extend(unread);
        if self.unsaved.starts.as_deref() == Some(root) {
            self.say_text_is_back(back.len());
        }
        self.unsaved.waiting.extend(back);
        self.show_unsaved();
        true
    }

    /// No window shows the project at ROOT any more: its files that no tab has read are not held.
    pub(crate) fn forget_unsaved_of(&mut self, root: &Path) {
        self.unsaved.kept.retain(|p| !p.starts_with(root));
        self.unsaved.waiting.retain(|p| !p.starts_with(root));
    }

    /// The notice of a start that has the text of N files from the last time.
    pub(crate) fn say_text_is_back(&mut self, n: usize) {
        self.notices.post(Notice {
            source: "editor".into(),
            level: Level::Info,
            title: count_words(n),
            text: "Your text from the last time is back.".to_owned(),
            key: Some(DedupTag("unsaved:start".to_owned())),
            ..Notice::default()
        });
    }

    /// The files that wait for a window have their tabs in the first one that shows their project. The user has the keys
    /// where they were: only an empty window shows one of the files.
    pub(crate) fn show_unsaved(&mut self) {
        if self.unsaved.waiting.is_empty() {
            return;
        }
        let windows: Vec<u64> = self.wins.keys().copied().collect();
        let Some(first) = windows.first().copied() else {
            return;
        };
        let mut by: BTreeMap<u64, Vec<PathBuf>> = BTreeMap::new();
        for file in std::mem::take(&mut self.unsaved.waiting) {
            let shows = |os: &&u64| self.root_at(**os).is_some_and(|r| file.starts_with(r));
            let os = windows.iter().find(shows).copied().unwrap_or(first);
            by.entry(os).or_default().push(file);
        }
        for (os, files) in by {
            let empty = self.current_tab(os).is_none();
            if let Err(e) = self.open_tabs_of(os, &files, empty) {
                tracing::warn!("the files that are not saved have no tabs: {e}");
            }
        }
    }

    /// Each of FILES that no window shows has a tab in window OS; with SHOW the first one of them shows.
    fn open_tabs_of(&mut self, os: u64, files: &[PathBuf], show: bool) -> villa::Result<bool> {
        let shown: BTreeSet<PathBuf> = self
            .files_of_windows()
            .into_iter()
            .flat_map(|(_, files)| files)
            .collect();
        let mut left = files.iter().filter(|p| !shown.contains(*p));
        let first = if show { left.next() } else { None };
        let rest: Vec<&PathBuf> = left.collect();
        let none = first.is_none() && rest.is_empty();
        for path in rest {
            let r = Ref::File {
                path: path_text::encode(path),
                at: None,
            };
            let opts = OpenOpts {
                focus: Some(false),
                ..OpenOpts::default()
            };
            self.intent(os, |d, w| d.open(w, r, How::Pin, opts, Origin::User))
                .map_err(|r| villa::Error::refused(r.to_string()))?;
        }
        // last, so that it is the one that shows
        if let Some(path) = first {
            self.open_for_user(os, path, How::Pin)?;
        }
        Ok(!none)
    }

    /// The command `file.open-unsaved` in window OS.
    pub(crate) fn open_unsaved(&mut self, os: u64) -> villa::Result<Changed> {
        let files: Vec<PathBuf> = self.unsaved_paths().into_iter().collect();
        if !self.open_tabs_of(os, &files, true)? {
            return Err(villa::Error::invalid(
                "A window shows each file that is not saved.",
            ));
        }
        Ok(self.all_dirty())
    }

    /// The files that the tabs of each open window show.
    fn files_of_windows(&mut self) -> Vec<(u64, BTreeSet<PathBuf>)> {
        let snap = self.workbench.snapshot(&mut self.engine);
        let draft = snap.read();
        let files = |w: WinId| {
            draft
                .groups(w)
                .into_iter()
                .flat_map(|g| draft.tabs_of(g))
                .filter_map(|t| match &snap.parts().tabs.get(&t)?.r {
                    Ref::File { path, .. } => Some(PathBuf::from(path_text::decode(path))),
                    _ => None,
                })
                .collect()
        };
        self.wins.iter().map(|(os, w)| (*os, files(*w))).collect()
    }

    /// The files that are not saved and that only window ID shows.
    pub(crate) fn unsaved_only_in(&mut self, id: u64) -> Vec<PathBuf> {
        let unsaved = self.unsaved_paths();
        let windows = self.files_of_windows();
        unsaved
            .into_iter()
            .filter(|p| {
                let mut by = windows.iter().filter(|(_, files)| files.contains(p));
                by.next().is_some_and(|(os, _)| *os == id) && by.next().is_none()
            })
            .collect()
    }

    /// Window ID closed, and FILES, which only it showed, are not saved: one notice says that the text is kept.
    pub(crate) fn say_window_unsaved(&mut self, id: u64, files: Vec<PathBuf>) {
        if files.is_empty() {
            return;
        }
        let label = if files.len() == 1 {
            "Open it"
        } else {
            "Open them"
        };
        self.notices.post(Notice {
            source: "editor".into(),
            level: Level::Info,
            title: count_words(files.len()),
            text: format!("You closed window {id}. Your text is kept."),
            actions: vec![Action {
                id: "file.open-unsaved".to_owned(),
                label: label.to_owned(),
            }],
            key: Some(DedupTag(format!("unsaved:window:{id}"))),
            ..Notice::default()
        });
        self.all_dirty();
    }

    /// Why some text that is not saved is only in memory, so that a crash would lose it.
    fn trouble_now(&self) -> Option<Trouble> {
        self.unsaved.made.clone().or_else(|| self.text_trouble())
    }

    /// The user knows whether the texts that are not saved are kept: a notice comes when one is not, is there again when
    /// the reason is another one, and goes when all are. The status bar says it too ([`Unsaved::not_kept`]).
    pub(crate) fn say_trouble(&mut self) {
        let now = self.trouble_now();
        if now == self.unsaved.trouble {
            return;
        }
        let why = now.as_ref().map(ToString::to_string).unwrap_or_default();
        // a save needs no journal, and a full disk may still take one
        let what = match &now {
            Some(Trouble::DiskFull) => "Free some space, or save your files.",
            _ => "Save your files.",
        };
        self.notices.post(Notice {
            source: "editor".into(),
            level: Level::Warning,
            life: Life::Condition,
            title: "Your unsaved text is not protected".to_owned(),
            text: match why.trim_end_matches('.') {
                "" => String::new(),
                why => {
                    let mut why = why.to_owned();
                    if let Some(first) = why.get_mut(..1) {
                        first.make_ascii_uppercase();
                    }
                    format!("{why}. A crash would lose it. {what}")
                }
            },
            clear: now.is_none(),
            key: Some(DedupTag("unsaved:trouble".to_owned())),
            ..Notice::default()
        });
        self.unsaved.trouble = now;
    }

    /// The texts are not kept for the reason WHY, for a picture.
    pub(crate) fn made_trouble(&mut self, why: Trouble) {
        self.unsaved.made = Some(why);
        self.sync_chrome();
    }

    /// Window ID is to close. The last one stays while a save runs, and says so: the user sees the save end, or fail. A
    /// second close waits for nothing. Whether the window stays.
    pub(crate) fn stays_open(&mut self, id: u64) -> bool {
        let last = self.windows.len() == 1 && self.windows.contains_key(&id);
        let saves = self.docs.documents().saves_pending() > 0;
        if !last || !saves || self.unsaved.closing == Some(id) {
            return false;
        }
        self.unsaved.closing = Some(id);
        self.say_closing(true);
        true
    }

    /// The notice of a window that closes when the save has ended (ON), or none.
    pub(crate) fn say_closing(&mut self, on: bool) {
        self.notices.post(Notice {
            source: "editor".into(),
            level: Level::Info,
            life: Life::Condition,
            title: "The editor closes when the save ends".to_owned(),
            text: "It closes also when you close this notice. \u{201c}Close now\u{201d} does not wait, and your \
                   text is kept."
                .to_owned(),
            actions: vec![Action {
                id: "window.close".to_owned(),
                label: "Close now".to_owned(),
            }],
            clear: !on,
            key: Some(DedupTag("unsaved:closing".to_owned())),
            ..Notice::default()
        });
    }

    /// A save ended, and WRITTEN: it wrote its file. The window that waits for the saves closes after the last one; after
    /// one that failed it stays, with the notice that says why.
    pub(crate) fn closing_goes_on(&mut self, written: bool) {
        let Some(id) = self.unsaved.closing else {
            return;
        };
        if !written {
            self.unsaved.closing = None;
            self.say_closing(false);
        } else if self.docs.documents().saves_pending() == 0 {
            self.shell_acts.push((id, WindowAct::Close));
        }
    }

    /// The journals hold on the disk what was typed so far. The run loop calls it before the editor ends. A save that
    /// still runs when the windows went without the user's word ends first, or its time does.
    pub fn keep_unsaved(&mut self, b: &saman::Blocking) -> villa::Result<()> {
        let early = self.keep_early(b, SAVE_ENDS);
        let docs = self.docs.documents();
        if self.unsaved.closing.is_none() {
            docs.settle_saves_within(&self.notices, SAVE_ENDS);
        }
        docs.store().sync_journals(b)?;
        early
    }

    /// The titles of the tabs that say their file is not saved, for a test.
    pub fn unsaved_tabs(&mut self) -> Vec<String> {
        let snap = self.workbench.snapshot(&mut self.engine);
        let tabs = &snap.parts().tabs;
        tabs.values()
            .filter(|t| t.dirty)
            .map(|t| t.title.clone())
            .collect()
    }

    /// The Explorer's rows that say a file is not saved, for a test: a file's name, or `name/` of a closed folder.
    pub fn unsaved_rows(&mut self) -> Vec<String> {
        match self.explorers.values().next() {
            Some(x) => x.unsaved_rows(&mut self.engine),
            None => Vec::new(),
        }
    }

    /// The Explorer's rows whose file is gone from the disk, for a test: their names.
    pub fn gone_rows(&mut self) -> Vec<String> {
        match self.explorers.values().next() {
            Some(x) => x.gone_rows(&mut self.engine),
            None => Vec::new(),
        }
    }
}
