//! What the editor holds for each project that a window shows, and not for the program: the read of its index and the
//! branch it is on (docs/develop/ui.md, "The project of a part"). The status line of a window says its own project's.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use runstav::methods::explorer::Head;

use crate::frame::App;
use crate::index::{self, Index};
use crate::project::Project;

/// The state of one project.
pub(crate) struct ProjectState {
    /// The task that reads the project's index; it ends with the state.
    _watch: Index,
    /// The index as the hub last said it.
    pub(crate) held: index::Held,
    /// The branch, or the commit with no branch, and how many commits it is ahead and behind. The hub's answer for the
    /// project's own folder says it ([`App::explorer_told`]), again after each change of it.
    pub(crate) branch: Head,
}

/// The states, by the root of the project. A scene or a test with no project has one under the empty path.
#[derive(Default)]
pub(crate) struct ProjectStates {
    of: BTreeMap<PathBuf, ProjectState>,
    /// The reads of the projects that went, for the next ones.
    spare: Vec<index::Held>,
}

impl App {
    /// Each project that a window shows has its state, and a project that no window shows has none. It runs in the step
    /// that changes what the windows show. THERE: the folder of a new one is there, so its index is followed and its
    /// journals are read.
    pub(crate) fn sync_project_states(&mut self, there: bool) {
        let roots: BTreeSet<PathBuf> = self.open_projects.roots().map(Path::to_path_buf).collect();
        let gone: Vec<PathBuf> = self
            .states
            .of
            .keys()
            .filter(|root| !roots.contains(*root))
            .cloned()
            .collect();
        for root in gone {
            if let Some(state) = self.states.of.remove(&root) {
                state.held.clear(&mut self.engine);
                self.states.spare.push(state.held);
            }
            self.forget_unsaved_of(&root);
            self.forget_offers_of(&root);
        }
        for root in roots {
            if self.states.of.contains_key(&root) {
                continue;
            }
            let watch = match &self.link {
                Some(link) if there => Index::open(link, root.to_string_lossy().into_owned()),
                _ => Index::none(),
            };
            self.state_of_root(&root)._watch = watch;
            self.scan_unsaved(&root);
            // what that project turns off stands on its window's page
            self.read_off();
        }
    }

    /// The state of the project at ROOT, made with no read when there is none yet: a picture's made project.
    pub(crate) fn state_of_root(&mut self, root: &Path) -> &mut ProjectState {
        let (engine, spare) = (&mut self.engine, &mut self.states.spare);
        self.states
            .of
            .entry(root.to_path_buf())
            .or_insert_with(|| ProjectState {
                _watch: Index::none(),
                held: spare.pop().unwrap_or_else(|| index::Held::new(engine)),
                branch: Head::default(),
            })
    }

    /// The state of the project that window OS shows.
    pub(crate) fn state_at(&self, os: u64) -> Option<&ProjectState> {
        let root = self.root_at(os).unwrap_or_else(|| Path::new(""));
        self.states.of.get(root)
    }

    /// The read of the index of the project that window OS shows; one that holds nothing when it has none.
    pub(crate) fn index_at(&self, os: u64) -> index::Held {
        self.state_at(os).map_or(self.held, |s| s.held)
    }

    /// The read of the index of the project that some window shows.
    pub(crate) fn index_here(&self) -> index::Held {
        let state = self.root_here().and_then(|root| self.states.of.get(root));
        state.map_or(self.held, |s| s.held)
    }

    /// The hub read the index of the project at ROOT: kept when a window shows the project. Whether something shows.
    pub(crate) fn index_came(&mut self, read: index::View) -> bool {
        let Some(state) = self.states.of.get(Path::new(&read.root)) else {
            return false;
        };
        state.held.accept(&mut self.engine, read)
    }

    /// The project at ROOT is on the branch HEAD; whether that is news.
    pub(crate) fn branch_came(&mut self, root: &Path, head: Head) -> bool {
        let state = self.state_of_root(root);
        std::mem::replace(&mut state.branch, head.clone()) != head
    }

    /// The hub's read of the index of a project, as it comes, for a test.
    #[doc(hidden)]
    pub fn index_came_for_test(&mut self, read: index::View) {
        self.index_came(read);
        self.sync_chrome();
        self.all_dirty();
    }

    /// The project at ROOT is on the branch NAME, for a test.
    #[doc(hidden)]
    pub fn branch_came_for_test(&mut self, root: &Path, name: &str) {
        let head = Head {
            branch: Some(name.to_owned()),
            ..Head::default()
        };
        self.branch_came(root, head);
        self.sync_chrome();
        self.all_dirty();
    }

    /// The hub says that the project at ROOT lacks MISSING, for a test.
    #[doc(hidden)]
    pub fn missing_came_for_test(
        &mut self,
        root: &Path,
        missing: runstav::methods::shelf::Missing,
    ) {
        let number = self.extensions.made_ask(root);
        let told = crate::extensions::ExtMsg::Missing(root.to_path_buf(), number, Ok(missing));
        self.extensions_told(&told);
        self.all_dirty();
    }

    /// An answer to an older question about the project at ROOT comes now, for a test.
    #[doc(hidden)]
    pub fn late_missing_came_for_test(
        &mut self,
        root: &Path,
        missing: runstav::methods::shelf::Missing,
    ) {
        // the numbers of the questions start at 1
        let told = crate::extensions::ExtMsg::Missing(root.to_path_buf(), 0, Ok(missing));
        self.extensions_told(&told);
        self.all_dirty();
    }

    /// Window OS shows the page of an extension over a made list, for a test.
    #[doc(hidden)]
    pub fn extensions_page_for_test(&mut self, os: u64) -> villa::Result<()> {
        self.hold_extensions(os, "page")
    }

    /// The hub says that the project at ROOT turns OFF off, for a test.
    #[doc(hidden)]
    pub fn off_came_for_test(&mut self, root: &Path, off: &[&str]) {
        let off = off.iter().map(|id| (*id).to_owned()).collect();
        let told = crate::extensions::ExtMsg::Off(root.to_path_buf(), Some(off));
        self.extensions_told(&told);
        self.all_dirty();
    }

    /// Window OS opens the project of PATH and the other windows keep theirs, for a test that has no hub to look for
    /// the folder.
    #[doc(hidden)]
    pub fn show_project_in_for_test(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        path: &Path,
    ) -> villa::Result<()> {
        let project = Project::open(b, path)?;
        self.opened_as(Some(os), project, crate::restore::Comes::Asked);
        Ok(())
    }
}
