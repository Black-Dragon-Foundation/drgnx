//! The target of the Clipboard view of a window: the text of that window that had the keys last. The tabs are noted at the
//! end of each turn ([`App::note_targets`]), and a tab that has no text any more is passed over, so the target is then the
//! one before it.

use mynd::Obj;
use mynd::view::ViewModel;
use smidja::TabId;

use crate::frame::App;

/// Where a piece goes in.
#[derive(Clone, PartialEq)]
pub(crate) struct Target {
    pub tab: TabId,
    pub view: Obj<ViewModel>,
    /// The name of its file.
    pub name: String,
    /// Its tab is the one that its group shows, and it compares nothing, so the user can see the text.
    pub shows: bool,
    /// Why it takes no text.
    pub off: Option<String>,
}

impl App {
    /// The text that has the keys in each window is the window's target from now on.
    pub(crate) fn note_targets(&mut self) {
        let mut now = Vec::new();
        for os in self.windows.keys() {
            let view = self.docs.docs().keys_view(*os);
            let tab = view.and_then(|v| self.tab_of_view(v));
            if let Some(tab) = tab.filter(|t| self.file_of_tab(*t).is_some()) {
                now.push((*os, tab));
            }
        }
        for (os, tab) in now {
            let tabs = self.clip.targets.entry(os).or_default();
            if tabs.last() != Some(&tab) {
                tabs.retain(|t| *t != tab);
                tabs.push(tab);
            }
        }
    }

    /// The target of window OS; none when none of its texts had the keys.
    pub(crate) fn clip_target(&mut self, os: u64) -> Option<Target> {
        let tabs = self.clip.targets.get(&os)?.clone();
        let (tab, view, path) = tabs.into_iter().rev().find_map(|tab| {
            let (of, path) = self.file_of_tab(tab)?;
            let view = self.view_of_tab(tab).filter(|_| of == os)?;
            Some((tab, view, path.to_path_buf()))
        })?;
        let snap = self.workbench.snapshot(&mut self.engine);
        let mut groups = snap.parts().groups.values();
        let name = path.file_name().unwrap_or(path.as_os_str());
        Some(Target {
            tab,
            view,
            name: name.to_string_lossy().into_owned(),
            shows: groups.any(|g| g.active == Some(tab)) && !self.is_compared(tab),
            off: self.docs.docs().editable(view).err().map(|e| e.to_string()),
        })
    }
}
