//! The window's own frame, where the desktop draws none: the band at its edges that resizes it, the free part of the title
//! row that moves it, and the title that the desktop shows for it (docs/develop/ui.md, "The window's own frame"). The app
//! only finds the place. The desktop moves and resizes the window: it takes the pointer from the press on, so no move of
//! the pointer and no release comes back.
//!
//! The title row says with its tags what a place in it is ([`mynd::Documents::tag`]): `title` is the row, `title-name` the
//! button with the project's name and `title-search` the search icon. What has a `press` or another tag takes its own
//! clicks.

use kvardi::{Lp, WindowPos};
use skel::api::{
    NHSHELL_CURSOR_RESIZE_EW, NHSHELL_CURSOR_RESIZE_NESW, NHSHELL_CURSOR_RESIZE_NS,
    NHSHELL_CURSOR_RESIZE_NWSE, NHSHELL_EDGE_BOTTOM, NHSHELL_EDGE_LEFT, NHSHELL_EDGE_RIGHT,
    NHSHELL_EDGE_TOP,
};
use skel::event::{
    NHSHELL_STATE_FULLSCREEN, NHSHELL_STATE_MAXIMIZED, NHSHELL_STATE_TILED_B,
    NHSHELL_STATE_TILED_L, NHSHELL_STATE_TILED_R, NHSHELL_STATE_TILED_T,
};
use smidja::{Parts, Ref, WinId};

use crate::drag::{Active, Held};
use crate::frame::{App, Changed, WindowAct};
use crate::turn::Desktop;

/// How wide the band at an edge is: the room between the window's edge and its cards, so it lies over no scroll bar.
const BAND: Lp = Lp(6.0);
/// How far a corner reaches along each of its two edges.
const CORNER: Lp = Lp(16.0);
/// macOS has a title bar and a band of its own (`skel`'s `macos/resize.rs`), which take their presses first.
const DESKTOPS_OWN: bool = cfg!(target_os = "macos");

/// A place in the title row that moves the window.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    /// The project's name or the search icon: a click on it is a click on a button.
    Press,
    /// One of the two, under what it opened.
    Covered,
    /// Where nothing takes a click.
    Free,
}

/// The shape of the pointer over the window's EDGES; none for no edge.
pub(crate) fn edge_shape(edges: u32) -> Option<u32> {
    const TOP_LEFT: u32 = NHSHELL_EDGE_TOP | NHSHELL_EDGE_LEFT;
    const BOTTOM_RIGHT: u32 = NHSHELL_EDGE_BOTTOM | NHSHELL_EDGE_RIGHT;
    Some(match edges {
        0 => return None,
        NHSHELL_EDGE_TOP | NHSHELL_EDGE_BOTTOM => NHSHELL_CURSOR_RESIZE_NS,
        NHSHELL_EDGE_LEFT | NHSHELL_EDGE_RIGHT => NHSHELL_CURSOR_RESIZE_EW,
        TOP_LEFT | BOTTOM_RIGHT => NHSHELL_CURSOR_RESIZE_NWSE,
        _ => NHSHELL_CURSOR_RESIZE_NESW,
    })
}

impl App {
    /// The edges (`NHSHELL_EDGE_*`) that a press at AT in window OS resizes; 0 for none. A maximised window or one with the
    /// full screen has none, a tiled one none at the edges where it is tiled, and a button at an edge takes its own press.
    pub(crate) fn edges_at(&self, os: u64, at: WindowPos) -> u32 {
        let Some(states) = self.windows.get(&os).map(|w| w.states) else {
            return 0;
        };
        if DESKTOPS_OWN || states & (NHSHELL_STATE_MAXIMIZED | NHSHELL_STATE_FULLSCREEN) != 0 {
            return 0;
        }
        let scale = self.scale_of(os);
        let (wide, high) = self.size_px(os).unwrap_or_default();
        let (x, y) = scale.pixel(at);
        if x.0 < 0 || y.0 < 0 || x.0 >= wide || y.0 >= high {
            return 0;
        }
        let (band, corner) = (BAND.to_px(&scale).0, CORNER.to_px(&scale).0);
        // each edge that is free, and how far the pointer is from it
        let near = [
            (NHSHELL_EDGE_TOP, NHSHELL_STATE_TILED_T, y.0),
            (NHSHELL_EDGE_BOTTOM, NHSHELL_STATE_TILED_B, high - 1 - y.0),
            (NHSHELL_EDGE_LEFT, NHSHELL_STATE_TILED_L, x.0),
            (NHSHELL_EDGE_RIGHT, NHSHELL_STATE_TILED_R, wide - 1 - x.0),
        ];
        let within = |reach: i32| {
            near.iter()
                .filter(|(_, tiled, away)| states & tiled == 0 && *away < reach)
                .fold(0, |all, (edge, ..)| all | edge)
        };
        let taken = self.docs.docs().press_at(os, self.lp_at(os, at));
        if within(band) == 0 || taken.is_some() {
            return 0;
        }
        let mut edges = within(corner);
        // a window smaller than two corners: the edge that the pointer is at, not the one across
        for pair in [
            NHSHELL_EDGE_TOP | NHSHELL_EDGE_BOTTOM,
            NHSHELL_EDGE_LEFT | NHSHELL_EDGE_RIGHT,
        ] {
            if edges & pair == pair {
                edges &= !pair | within(band);
            }
        }
        edges
    }

    /// What the place AT in window OS is in its title row; none for the row's other parts, and outside it.
    fn title_place(&self, os: u64, at: WindowPos) -> Option<Place> {
        let lp = self.lp_at(os, at);
        let docs = self.docs.docs();
        let Some(hit) = docs.hit(os, lp) else {
            // a layer is open, and the window under it has no hit: what opens one is found by its place
            let on = |tag: &str| {
                let mut there = docs.tagged(os, tag).into_iter();
                there.any(|b| docs.placed(b).is_some_and(|p| p.rect.contains(lp)))
            };
            return (on("title-name") || on("title-search")).then_some(Place::Covered);
        };
        match hit.blocks.iter().find_map(|b| docs.tag(*b))? {
            "title-name" | "title-search" => Some(Place::Press),
            "title" if docs.press_at(os, lp).is_none() => Some(Place::Free),
            _ => None,
        }
    }

    /// The primary button went down at AT in window OS: at an edge the desktop resizes the window from now on. On the
    /// title row the press may become a move ([`App::title_dragged`]). The second press of a double click makes the
    /// window as large as the desktop, or as it was; on the project's name and on the search icon it does nothing, as
    /// the first click opened what it would close. None where the frame has no part.
    pub(crate) fn frame_press(&mut self, os: u64, at: WindowPos, time_ns: u64) -> Option<Changed> {
        let edges = self.edges_at(os, at);
        if edges != 0 {
            self.active_drag = Some(Active {
                os,
                held: Held::Given,
            });
            return Some(self.shell_act(os, WindowAct::Resize(edges)));
        }
        let place = self.title_place(os, at)?;
        let again = self.press_count(os, at, time_ns) > 1;
        let (held, got) = match place {
            Place::Free if again => {
                // a third press begins anew
                self.presses.remove(&os);
                (Held::Given, self.press(os, "window.maximise", None))
            }
            Place::Press | Place::Covered if again => (Held::Given, Changed::Nothing),
            // a click beside what is open closes it, also this one
            Place::Covered => return None,
            Place::Press | Place::Free => (Held::Title { from: at }, Changed::Nothing),
        };
        self.active_drag = Some(Active { os, held });
        Some(got)
    }

    /// The pointer moved from FROM, where the title row of window OS was pressed, to AT: from the distance on that a tab
    /// needs too, the desktop moves the window. None before that.
    pub(crate) fn title_dragged(
        &mut self,
        os: u64,
        from: WindowPos,
        at: WindowPos,
    ) -> Option<Changed> {
        let far = f64::from(self.fixed.drag_px);
        if DESKTOPS_OWN || ((at.x - from.x).abs() < far && (at.y - from.y).abs() < far) {
            return None;
        }
        self.presses.remove(&os);
        self.active_drag = Some(Active {
            os,
            held: Held::Given,
        });
        Some(self.shell_act(os, WindowAct::Move))
    }

    /// The button went up in window OS while the frame had it: a move or a resize that the desktop was not asked for yet
    /// has no pointer to follow.
    pub(crate) fn frame_released(&mut self, os: u64) {
        self.shell_acts.retain(|(window, act)| {
            *window != os || !matches!(act, WindowAct::Move | WindowAct::Resize(_))
        });
    }

    /// The secondary button went down at AT in window OS: on the free part of the title row the desktop shows its menu of
    /// the window there. None elsewhere.
    pub(crate) fn frame_menu(&mut self, os: u64, at: WindowPos) -> Option<Changed> {
        if self.title_place(os, at) != Some(Place::Free) {
            return None;
        }
        let (x, y) = (at.x.round() as i32, at.y.round() as i32);
        Some(self.shell_act(os, WindowAct::Menu { x, y }))
    }

    /// The desktop has the title of each window that the window shows now: the file, then the project. It is asked only for
    /// one that changed.
    pub(crate) fn sync_titles(&mut self, desk: &mut dyn Desktop) {
        let snap = self.workbench.snapshot(&mut self.engine);
        let titles: Vec<(u64, String)> = self
            .wins
            .iter()
            .map(|(os, win)| (*os, self.title_of(snap.parts(), *win)))
            .collect();
        for (os, title) in titles {
            let Some(w) = self.windows.get_mut(&os).filter(|w| w.title != title) else {
                continue;
            };
            if let Err(e) = desk.set_title(os, &title) {
                tracing::warn!("window {os} keeps its title: {e}");
            }
            w.title = title;
        }
    }

    /// The title of workbench window WIN: `main.rs, aurora`, and with no file the project alone. Only a file's name goes
    /// into it: the title of another tab can be a text that the user copied.
    fn title_of(&self, parts: &Parts, win: WinId) -> String {
        let tab = crate::nav::shown_tab(parts, win).and_then(|t| parts.tabs.get(&t));
        let file = tab.filter(|t| matches!(t.r, Ref::File { .. }) && !t.title.is_empty());
        let os = self
            .wins
            .iter()
            .find(|(_, w)| **w == win)
            .map(|(os, _)| *os);
        let project = os
            .and_then(|os| self.root_at(os))
            .map(crate::restore::root_name);
        match (file, project) {
            (Some(file), Some(project)) => format!("{}, {project}", file.title),
            (Some(file), None) => file.title.clone(),
            (None, Some(project)) => project,
            (None, None) => self.title(),
        }
    }
}
