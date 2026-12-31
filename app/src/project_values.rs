//! The values of a setting that a project may have for itself, for the projects that the windows show
//! (docs/guide/settings.md). The hub reads the project's files; with no hub the user's value holds.

use std::path::{Path, PathBuf};
use std::time::Duration;

use runstav::methods::settings::Got;
use serde_json::{Value, json};

use crate::frame::App;
use crate::link::Msg;

const DEADLINE: Duration = Duration::from_secs(10);

/// The key that a project may set, and that the editor uses.
const TAB: &str = "editor.tab-size";

impl App {
    /// The folders of the projects that the windows show.
    fn roots_shown(&self) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> = self
            .windows
            .keys()
            .filter_map(|os| self.root_at(*os))
            .map(Path::to_path_buf)
            .collect();
        roots.sort();
        roots.dedup();
        roots
    }

    /// Ask the hub for the tab size of each project that shows: they come back as [`Msg::ProjectTab`].
    pub(crate) fn read_project_values(&mut self) {
        let Some(link) = self.link.as_ref().filter(|l| l.hub().state().is_ready()) else {
            return;
        };
        for root in self.roots_shown() {
            let params = json!({ "key": TAB, "project": root.to_string_lossy() });
            let asked = link.hub().call::<_, Got>("settings/get", &params, DEADLINE);
            let link = link.clone();
            link.pool()
                .clone()
                .spawn("app:project-values", async move {
                    match asked.await {
                        Ok(got) => link.tell(Msg::ProjectTab(root, Box::new(got.value))),
                        Err(e) => tracing::warn!("{TAB} of a project was not read: {e}"),
                    }
                })
                .detach("a read ends with the hub's answer");
        }
    }

    /// The tab size of the project at ROOT is VALUE; whether a text changed. An answer for a project that no window
    /// shows any more changes nothing.
    pub(crate) fn project_tab_came(&mut self, root: &Path, value: &Value) -> bool {
        let Some(tab) = value.as_u64().and_then(|n| u32::try_from(n).ok()) else {
            return false;
        };
        if !self.roots_shown().iter().any(|r| r == root) {
            return false;
        }
        self.project_tabs.insert(root.to_path_buf(), tab);
        self.retab()
    }

    /// [`App::project_tab_came`] for a test, as the hub's answer comes.
    #[doc(hidden)]
    pub fn project_tab_for_test(&mut self, root: &Path, tab: u32) -> bool {
        self.project_tab_came(root, &json!(tab))
    }

    /// The tab width of the open text of FILE, for a test.
    #[doc(hidden)]
    pub fn tab_width(&mut self, file: &Path) -> Option<u32> {
        self.docs.documents().tab_of(file)
    }

    /// Each open text has the tab size of the project that its file is in, else the user's; whether one changed.
    pub(crate) fn retab(&mut self) -> bool {
        let roots = self.roots_shown();
        self.project_tabs.retain(|root, _| roots.contains(root));
        let tabs = self.project_tabs.clone();
        let user = self.fixed.tab_size;
        self.docs.documents().retab(move |file| {
            let in_project = file.and_then(|f| {
                let around = tabs.iter().filter(|(root, _)| f.starts_with(root));
                around.max_by_key(|(root, _)| root.as_os_str().len())
            });
            in_project.map_or(user, |(_, tab)| *tab)
        })
    }
}
