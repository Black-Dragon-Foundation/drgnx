//! A tab that is dragged: the mark on the tile that would take it, a drop in another window, and a drop outside the
//! window (docs/guide/tiles.md). The desktop says where the pointer is only to the window that was pressed. So a tab
//! that leaves its window is carried by the desktop's drag and drop, and the window under the pointer hears of it.
//! With one window there is nothing to drop on: a release outside it makes a new window.

use kvardi::{DevicePos, WindowPos};
use lykill::{KeyCode, KeyEvent, Named};
use smidja::{Drag, DropCommand, GroupId, MoveTarget, Side};

use crate::drag::Held;
use crate::frame::{App, Changed, WindowAct};
use crate::models::workbench::Tab;

/// The type of the data of a tab's drag: only this editor takes it.
pub(crate) const MIME: &str = "application/x-drgnx-tab";

/// The tab that the desktop carries.
pub(super) struct Dragged {
    drag: Drag,
    /// The window that the tab left.
    from: u64,
}

/// The tile that a drop on TARGET goes to, and the side of it that the new tile takes (none: into the tile).
fn mark_of(target: MoveTarget) -> Option<(GroupId, Option<Side>)> {
    match target {
        MoveTarget::Group(g) => Some((g, None)),
        MoveTarget::NewGroup(g, side) => Some((g, Some(side))),
        _ => None,
    }
}

/// The part of the tile that the mark of a drop at SIDE fills (`app/chrome/window.luau`), and its words.
pub(crate) fn mark_words(side: Option<Side>) -> (&'static str, &'static str) {
    match side {
        None => ("into", "Drop here"),
        Some(Side::Left) => ("left", "Drop: a new tile at the left"),
        Some(Side::Up) => ("up", "Drop: a new tile above"),
        Some(Side::Right) => ("right", "Drop: a new tile at the right"),
        Some(Side::Down) => ("down", "Drop: a new tile below"),
    }
}

/// Whether HELD is a tab that was moved far enough to be a drag.
fn is_tab(held: &Held) -> bool {
    matches!(held, Held::Workbench(d) if d.tab().is_some() && d.started())
}

impl App {
    /// Put MARK on its tile (none: no mark); whether it changed.
    pub(crate) fn set_drop_mark(&mut self, mark: Option<(GroupId, Option<Side>)>) -> bool {
        if self.tiles.mark == mark {
            return false;
        }
        self.tiles.mark = mark;
        self.sync_chrome();
        true
    }

    /// The mark of a drop: the tile and its side.
    pub(crate) fn drop_mark(&self) -> Option<(GroupId, Option<Side>)> {
        self.tiles.mark
    }

    /// Where DRAG would drop at AT in window OS, with its mark; and whether the mark changed.
    pub(crate) fn aim(
        &mut self,
        os: u64,
        drag: &mut Drag,
        at: WindowPos,
    ) -> (Option<MoveTarget>, bool) {
        let over = self.over(os, at);
        let cards = self.card_rects(os);
        let snap = self.workbench.snapshot(&mut self.engine);
        let (x, y) = self.scale_of(os).pixel(at);
        let draft = smidja::WorkbenchRead::read(&snap);
        drag.motion(&draft, &cards, x.0, y.0);
        let target = drag.zone(&draft, &cards, &over).map(|(t, _)| t);
        let changed = self.set_drop_mark(target.and_then(mark_of));
        (target, changed)
    }

    /// Whether AT is past the edges of window OS.
    fn outside(&self, os: u64, at: WindowPos) -> bool {
        self.window(os).is_some_and(|w| {
            at.x < 0.0 || at.y < 0.0 || at.x >= f64::from(w.size.0) || at.y >= f64::from(w.size.1)
        })
    }

    /// Whether HELD of window OS is a tab that left it at AT, with another window to go to.
    pub(crate) fn leaves(&self, os: u64, held: &Held, at: WindowPos) -> bool {
        is_tab(held) && self.window_ids().len() > 1 && self.outside(os, at)
    }

    /// The tab of DRAG is given to the desktop to carry.
    pub(crate) fn carry_away(&mut self, os: u64, drag: Drag) -> Changed {
        self.tiles.dragged = Some(Dragged { drag, from: os });
        self.set_drop_mark(None);
        self.shell_act(os, WindowAct::DragTab);
        self.all_dirty()
    }

    /// The tab that the desktop carries came into window OS at AT, or moved there.
    pub(crate) fn tab_over(&mut self, os: u64, at: DevicePos, came: bool) -> Changed {
        let Some(mut d) = self.tiles.dragged.take() else {
            return Changed::Nothing;
        };
        // a window of another project gives no mark and does not accept the drag
        if self.root_at(os) != self.root_at(d.from) {
            self.tiles.dragged = Some(d);
            return self.tab_away();
        }
        if came {
            self.shell_act(os, WindowAct::DragAccept);
        }
        let at = self.scale_of(os).window_pos(at);
        let (_, changed) = self.aim(os, &mut d.drag, at);
        self.tiles.dragged = Some(d);
        if changed {
            self.all_dirty()
        } else {
            Changed::Nothing
        }
    }

    /// The carried tab left a window.
    pub(crate) fn tab_away(&mut self) -> Changed {
        if self.set_drop_mark(None) {
            self.all_dirty()
        } else {
            Changed::Nothing
        }
    }

    /// The carried tab was dropped in window OS at AT.
    pub(crate) fn tab_dropped(&mut self, os: u64, at: DevicePos) -> Changed {
        let Some(mut d) = self.tiles.dragged.take() else {
            return Changed::Nothing;
        };
        let at = self.scale_of(os).window_pos(at);
        let same = self.root_at(os) == self.root_at(d.from);
        let target = same.then(|| self.aim(os, &mut d.drag, at).0).flatten();
        self.set_drop_mark(None);
        let tab = d.drag.tab();
        let cmd = match (tab, target) {
            (Some(tab), Some(target)) if mark_of(target).is_some() => {
                Some(DropCommand::TabMove { tab, target })
            }
            _ => None,
        };
        self.shell_act(os, WindowAct::DragFinish(cmd.is_some()));
        let Some(cmd) = cmd else {
            return self.all_dirty();
        };
        let done = self.run_drop(os, &cmd);
        self.keys_follow_tile(os);
        self.shell_act(os, WindowAct::Activate(None));
        done
    }

    /// The desktop's drag ended: nothing is carried.
    pub(crate) fn tab_drag_done(&mut self) -> Changed {
        self.tiles.dragged = None;
        self.tab_away()
    }

    /// A press ends what was left of a drag that the desktop did not end.
    pub(crate) fn forget_tab_drag(&mut self) {
        self.tiles.dragged = None;
        self.set_drop_mark(None);
    }

    /// The tab of window OS was let go outside it, with no window to take it: it gets a window of its own.
    pub(crate) fn tear_out(&mut self, os: u64, tab: smidja::TabId) -> Changed {
        self.tiles.carried = Some(tab);
        self.shell_act(os, WindowAct::NewWindow)
    }

    /// The tab of window OS at AT: its body or its close button.
    fn tab_at(&mut self, os: u64, at: WindowPos) -> Option<smidja::TabId> {
        if self.covered(os) {
            return None;
        }
        let lp = self.lp_at(os, at);
        let (cmd, arg) = self.docs.docs().press_at(os, lp)?;
        if !matches!(cmd.0.as_str(), "tab.activate" | "tab.close") {
            return None;
        }
        let tab = arg?.downcast::<Tab>()?;
        self.workbench
            .snapshot(&mut self.engine)
            .tab_id(tab)
            .map(smidja::TabId)
    }

    /// The middle button went down or up (DOWN) at AT in window OS: pressed and let go on one tab, it closes it.
    pub(crate) fn middle_button(&mut self, os: u64, at: WindowPos, down: bool) -> Changed {
        let on = self.tab_at(os, at).map(|tab| (os, tab));
        if down {
            self.tiles.middle = on;
            return Changed::Nothing;
        }
        match (self.tiles.middle.take(), on) {
            (Some(was), Some((os, tab))) if was == (os, tab) => match self.close_tab(os, tab) {
                Ok(()) => self.all_dirty(),
                Err(r) => {
                    tracing::debug!("a middle click closed no tab: {r}");
                    Changed::Nothing
                }
            },
            _ => Changed::Nothing,
        }
    }

    /// Escape while a tab is held takes it back.
    pub(super) fn drag_key(&mut self, os: u64, ev: KeyEvent) -> Option<Changed> {
        let holds = self
            .active_drag
            .as_ref()
            .is_some_and(|a| a.os == os && is_tab(&a.held));
        if !holds || ev.key != KeyCode::Named(Named::Escape) {
            return None;
        }
        self.active_drag = None;
        self.set_drop_mark(None);
        Some(self.all_dirty())
    }
}
