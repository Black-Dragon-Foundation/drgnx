//! The documents of the side views. Their names come from one place, so that a window can have its own one.
//!
//! A side view holds what belongs to a window (the scroll, the selection, the open folders, the text of a filter, a
//! status line) over what belongs to the window's project (the files, the Git state, the breakpoints and the sessions,
//! the state of the index). `docs/develop/ui.md`, "The project of a part", has the rule.

use smidja::WinId;

use crate::frame::App;

/// A view that stands at a side of a window, or in its status bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SideView {
    Explorer,
    Scm,
    RunDebug,
    Index,
    Work,
}

/// The kinds that have a document for each window. A part adds its kind here when it registers those documents; until
/// then every window shows the one document of the kind.
const PER_WINDOW: &[SideView] = &[
    SideView::Explorer,
    SideView::Scm,
    SideView::RunDebug,
    SideView::Work,
];

/// The window's place that keeps the bare names: the first one of the layout. A place is kept over a restart.
pub(crate) const FIRST: WinId = WinId(1);

impl SideView {
    pub(crate) const ALL: [Self; 5] = [
        Self::Explorer,
        Self::Scm,
        Self::RunDebug,
        Self::Index,
        Self::Work,
    ];

    /// The name of the kind's document in the first window, and in the declarations of the workbench.
    fn base(self) -> &'static str {
        match self {
            Self::Explorer => "explorer",
            Self::Scm => crate::scm::DOC,
            Self::RunDebug => crate::debug::DOC,
            Self::Index => "index",
            Self::Work => crate::work::PLACE,
        }
    }

    /// The name of the document that the window at PLACE has for itself; none where it shows the bare one.
    pub(crate) fn own(self, place: WinId) -> Option<String> {
        let own = PER_WINDOW.contains(&self) && place != FIRST;
        own.then(|| format!("{}@{}", self.base(), place.0))
    }

    /// The name of the document that the window at PLACE shows for this view.
    pub(crate) fn doc(self, place: WinId) -> String {
        self.own(place).unwrap_or_else(|| self.base().to_owned())
    }
}

/// The document that the window at PLACE shows where a declaration says VIEW: a side view's own one, else VIEW.
pub(crate) fn named(view: &str, place: WinId) -> String {
    let kind = SideView::ALL.into_iter().find(|k| k.base() == view);
    kind.map_or_else(|| view.to_owned(), |k| k.doc(place))
}

impl App {
    /// [`named`] for window OS.
    pub(crate) fn side_doc(&self, os: u64, view: &str) -> String {
        let place = self.wins.get(&os).copied();
        place.map_or_else(|| view.to_owned(), |w| named(view, w))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_window_keeps_the_bare_names_and_no_two_kinds_share_one() {
        let names: Vec<String> = SideView::ALL.iter().map(|k| k.doc(FIRST)).collect();
        assert_eq!(
            names,
            ["explorer", "source-control", "run-debug", "index", "work"]
        );
        assert_eq!(named("agents", WinId(2)), "agents");
    }
}
