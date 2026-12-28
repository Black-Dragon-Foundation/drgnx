//! The files whose text is not saved (docs/develop/text-pane.md): the marks they have, and what the end of a window and a
//! start say of them. Nothing asks the user: the text is in the journals, and it is there again.
//!
//! The truth is the state of each open text ([`is_unsaved`]). A file that no tab has shown since the start has no text
//! here: its journal says that it has some, which [`Unsaved`] keeps until the file is read.

use runstav::path_text;
use serde_json::json;
use skjal::DocState;
use smidja::{How, OpenOpts, Origin, Ref, WinId, WorkbenchRead};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use tidindi::{Action, DedupTag, Level, Notice};

use crate::frame::{App, Changed};
use crate::link::Msg;

bod::command! {
    id: "file.open-unsaved",
    title: "Open the files that are not saved",
    doc: "Open a tab for each file whose text is not saved and that no window shows.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "file": "open-unsaved" })),
}

/// What the journals say, beside the texts that are open.
#[derive(Default)]
pub(crate) struct Unsaved {
    /// The folder of the journals; none in an app that keeps no text.
    pub streams: Option<PathBuf>,
    /// The project's files whose journal has text that is not saved, and that were not read since.
    kept: BTreeSet<PathBuf>,
    /// The files of the start that wait for a window.
    waiting: Vec<PathBuf>,
}

impl Unsaved {
    /// The file PATH was read: its text says from now on whether it is saved.
    pub(crate) fn has_text(&mut self, path: &Path) {
        self.kept.remove(path);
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

    /// The folder of the journal of the file PATH: the open project's, else that of the file's own folder.
    pub(crate) fn journal_root(&self, path: &Path) -> Option<PathBuf> {
        let streams = self.unsaved.streams.as_ref()?;
        let root = match &self.project {
            Some(p) => p.root(),
            None => path.parent()?,
        };
        Some(runstav::paths::journal_dir_in(streams, root))
    }

    /// A project opened: its journals are read off this thread for the files that have text from the last time
    /// ([`Msg::Unsaved`]).
    pub(crate) fn scan_unsaved(&mut self) {
        self.unsaved.kept.clear();
        self.unsaved.waiting.clear();
        let (Some(streams), Some(project)) = (&self.unsaved.streams, &self.project) else {
            return;
        };
        let root = project.root().to_path_buf();
        let journals = runstav::paths::journal_dir_in(streams, &root);
        let post = self.post.clone();
        self.io.run("app:unsaved", move |b| {
            let files = skjal::unsaved_files(b, &journals)?;
            if !files.is_empty() {
                post.send(Msg::Unsaved { root, files });
            }
            Ok(())
        });
    }

    /// The journals of the project ROOT have text of FILES that is not saved: they have their marks, one notice says so,
    /// and their tabs come. Whether something shows.
    pub(crate) fn unsaved_found(&mut self, root: &Path, files: &[PathBuf]) -> bool {
        if self.project.as_ref().map(|p| p.root()) != Some(root) {
            return false;
        }
        // a file that was typed in since the start is not one of the last time
        let back: Vec<PathBuf> = files
            .iter()
            .filter(|p| self.text_came_back(p) != Some(false))
            .cloned()
            .collect();
        if back.is_empty() {
            return false;
        }
        self.unsaved.kept = back
            .iter()
            .filter(|p| self.text_came_back(p).is_none())
            .cloned()
            .collect();
        self.say_text_is_back(back.len());
        self.unsaved.waiting = back;
        self.show_unsaved();
        true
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

    /// The files that wait for a window have their tabs in the first one. The user has the keys where they were: only an
    /// empty window shows one of the files.
    pub(crate) fn show_unsaved(&mut self) {
        if self.unsaved.waiting.is_empty() {
            return;
        }
        let Some(os) = self.wins.keys().next().copied() else {
            return;
        };
        let files = std::mem::take(&mut self.unsaved.waiting);
        let empty = self.current_tab(os).is_none();
        if let Err(e) = self.open_tabs_of(os, &files, empty) {
            tracing::warn!("the files that are not saved have no tabs: {e}");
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

    /// The saves on their way end, and the journals hold on the disk what was typed so far. The run loop calls it before
    /// the editor ends.
    pub fn keep_unsaved(&mut self, b: &saman::Blocking) -> villa::Result<()> {
        let docs = self.docs.documents();
        docs.settle_saves(&self.notices);
        docs.store().sync_journals(b)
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
        match &self.explorer {
            Some(x) => x.unsaved_rows(&mut self.engine),
            None => Vec::new(),
        }
    }
}
