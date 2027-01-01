//! Drags in a window: a tab dropped on a card, a dock or a split divider dragged, and the thumb of a file's scroll bar.
//! For a tab and a divider `smidja` holds the rules ([`smidja::Drag`]); this module says what is under the pointer from
//! the documents' last frame ([`Documents::hit`], [`Documents::press_at`]) and where the cards are
//! ([`Documents::placed`]), and runs the one command such a drag ends in as an intent. A file's view is held from its
//! press: the view moves with the pointer, and the release runs nothing. [`App::pointer_press`], [`App::view_press`],
//! [`App::pointer_move`] and [`App::pointer_release`] are the whole path. There is one drag at a time, here.

use kvardi::WindowPos;
use mynd::view::ViewModel;
use mynd::{Grip, Obj};
use skel::api::{NHSHELL_CURSOR_DEFAULT, NHSHELL_CURSOR_TEXT};
use skel::event::{NHSHELL_MOD_ALT, NHSHELL_MOD_META, NHSHELL_MOD_SHIFT};
use smidja::{
    Axis, Card, CardId, Cards, Drag, DropCommand, GroupId, Origin, Over, Region, TabId, Zone,
};

use crate::frame::{App, Changed};
use crate::models::workbench::{Group, Tab};

/// The command a click on a tab runs: a press on it is the start of a drag, never a control.
const TAB: &str = "tab.activate";

/// A drag that started in OS window `os`.
pub(crate) struct Active {
    pub(crate) os: u64,
    pub(crate) held: Held,
}

/// What the pointer holds.
pub(crate) enum Held {
    /// A tab or a divider.
    Workbench(Drag),
    /// The scroll bar's thumb of a file's view, `grab` logical px under its top. `n` is the store's number of the view:
    /// the model of a closed view is used again, for another.
    Thumb {
        view: Obj<ViewModel>,
        n: u64,
        grab: mynd::view::BarGrab,
    },
    /// The text of a file's view: the selection goes from what the press selected (`grip`) to the pointer, last seen
    /// at `at` (window px); a drag of columns has a selection in each row.
    Select {
        view: Obj<ViewModel>,
        n: u64,
        grip: Grip,
        at: WindowPos,
    },
    /// The text of a one-line field: the selection goes from where the press put the cursor to the pointer.
    Field { field: mynd::BlockId },
    /// The words of the list of this group (a conversation), with the pointer last seen at `at` (window px).
    Words { group: String, at: WindowPos },
    /// The title row, pressed at `from` where it is free, on the project's name or on the search field: a move takes the
    /// window along ([`crate::window_frame`]), and a release without one is a click.
    Title { from: WindowPos },
    /// Nothing more: the press did what it does (the desktop moves or resizes the window now, or it was the second one of
    /// a double click), and its release is no click.
    Given,
}

/// The last press on a file's text, on a piece or on the title row in a window: what tells a double or a triple press.
pub(crate) struct Press {
    time_ns: u64,
    at: WindowPos,
    count: u32,
}

impl Press {
    /// 1, 2 or 3.
    pub(crate) fn count(&self) -> u32 {
        self.count
    }
}

impl App {
    /// What the documents of window OS found at the pointer AT.
    pub(crate) fn over(&mut self, os: u64, at: WindowPos) -> Over {
        let lp = self.lp_at(os, at);
        let docs = self.docs.docs();
        let snap = self.workbench.snapshot(&mut self.engine);
        let Some(hit) = docs.hit(os, lp) else {
            return Over {
                group: None,
                tab: None,
                zone: Zone::Outside,
            };
        };
        let named = hit
            .blocks
            .iter()
            .filter_map(|b| docs.object(*b))
            .find_map(|o| o.downcast::<Group>())
            .and_then(|g| snap.group_id(g))
            .map(GroupId);
        let (mut tab, mut control) = (None, false);
        if let Some((cmd, arg)) = docs.press_at(os, lp) {
            if format!("{cmd}") == TAB {
                tab = arg
                    .and_then(|a| a.downcast::<Tab>())
                    .and_then(|t| snap.tab_id(t))
                    .map(TabId);
            } else {
                control = true;
            }
        }
        // A group's presentation is its tab strip: the body under it holds no block of the group, so the card the
        // pointer is in names the group there.
        let group = named.or_else(|| {
            let (x, y) = self.scale_of(os).pixel(at);
            let (x, y) = (x.0, y.0);
            self.card_rects(os).cards.iter().find_map(|c| match c.key {
                CardId::Group(g)
                    if x >= c.rect.x
                        && x < c.rect.x + c.rect.w
                        && y >= c.rect.y
                        && y < c.rect.y + c.rect.h =>
                {
                    Some(g)
                }
                _ => None,
            })
        });
        let zone = if control {
            Zone::Control
        } else if group.is_some() {
            Zone::Group
        } else {
            Zone::Outside
        };
        Over { group, tab, zone }
    }

    /// Where the tiles of window OS are.
    pub(crate) fn tile_rects(&mut self, os: u64) -> Vec<(GroupId, smidja::Rect)> {
        let mut tiles = Vec::new();
        for card in &self.card_rects(os).cards {
            if let CardId::Group(g) = card.key {
                tiles.push((g, card.rect));
            }
        }
        tiles
    }

    /// Where the cards of window OS are, in device px, as they are painted: a dock's card says which region it is (its
    /// tag).
    pub(crate) fn card_rects(&mut self, os: u64) -> Cards {
        let scale = self.scale_of(os);
        let size = self.size_px(os).unwrap_or_default();
        let mut out = Cards {
            scale: scale.effective(),
            width: size.0,
            height: size.1,
            cards: Vec::new(),
        };
        let docs = self.docs.docs();
        let Some(root) = self.docs.window_root(os).and_then(|r| docs.root(r)) else {
            return out;
        };
        let snap = self.workbench.snapshot(&mut self.engine);
        for card in docs.find(root, "card") {
            let Some(p) = docs.placed(card) else { continue };
            // a group's card shows its group a few blocks down (`app/chrome/window.luau`): the nearest one names it
            let mut look = std::collections::VecDeque::from(docs.children(card));
            let mut group = None;
            while let Some(c) = look.pop_front() {
                let shown = docs.object(c).and_then(|o| o.downcast::<Group>());
                group = shown.and_then(|g| snap.group_id(g));
                if group.is_some() {
                    break;
                }
                look.extend(docs.children(c));
            }
            let id = match (docs.tag(card), group) {
                (Some("left"), _) => CardId::Region(Region::Left),
                (Some("right"), _) => CardId::Region(Region::Right),
                (_, Some(g)) => CardId::Group(GroupId(g)),
                _ => continue,
            };
            let r = p.rect.to_px(&scale);
            out.cards.push(Card {
                key: id,
                rect: smidja::Rect {
                    x: r.x,
                    y: r.y,
                    w: r.w,
                    h: r.h,
                },
            });
        }
        out
    }

    /// The primary button went down at AT in window OS: a press on a tab or a divider may become a drag.
    pub fn pointer_press(&mut self, os: u64, at: WindowPos) {
        self.active_drag = None;
        self.forget_tab_drag();
        // what lies over the window: nothing under it is dragged
        if self.covered(os) {
            return;
        }
        if let Some(drag) = self.drag_at(os, at) {
            self.active_drag = Some(Active {
                os,
                held: Held::Workbench(drag),
            });
        }
    }

    /// The drag of a tab or a divider that a press at AT in window OS begins.
    fn drag_at(&mut self, os: u64, at: WindowPos) -> Option<Drag> {
        let &w = self.wins.get(&os)?;
        let over = self.over(os, at);
        let cards = self.card_rects(os);
        let snap = self.workbench.snapshot(&mut self.engine);
        let draft = smidja::WorkbenchRead::read(&snap);
        let (x, y) = self.scale_of(os).pixel(at);
        draft.drag_begin(w, &cards, &over, x.0, y.0)
    }

    /// The divider that a press at AT in window OS takes, by the axis it moves along. The palette and the list of
    /// projects lie over all of them.
    pub(crate) fn divider_at(&mut self, os: u64, at: WindowPos) -> Option<Axis> {
        if self.covered(os) {
            return None;
        }
        self.drag_at(os, at)?.divider()
    }

    /// The shape of the pointer while window OS holds something, wherever the pointer is.
    pub(crate) fn held_shape(&self, os: u64) -> Option<u32> {
        let held = &self.active_drag.as_ref().filter(|a| a.os == os)?.held;
        Some(match held {
            Held::Workbench(drag) => drag
                .divider()
                .map_or(NHSHELL_CURSOR_DEFAULT, crate::pointer::resize_shape),
            Held::Thumb { .. } | Held::Title { .. } => NHSHELL_CURSOR_DEFAULT,
            Held::Select { .. } | Held::Words { .. } | Held::Field { .. } => NHSHELL_CURSOR_TEXT,
            // the window's edge under the pointer says it
            Held::Given => return None,
        })
    }

    /// The primary button went down at AT in window OS on a file's view: what is held there is held at once, and the
    /// release is no click. None when AT is on no view (the click's path takes it). A field is held too, and its
    /// release is still a click: what a click outside of another thing does stays.
    pub(crate) fn view_press(&mut self, os: u64, at: WindowPos, time_ns: u64) -> Option<Changed> {
        // a divider whose hit area reaches over the view's edge wins
        if self.active_drag.is_some() || self.docs.docs().picking().is_some() {
            return None;
        }
        let lp = self.lp_at(os, at);
        // also the field of a card that lies over the views
        if self.docs.docs().field_lies_at(os, lp) {
            let count = self.press_count(os, at, time_ns);
            let extend = self.mods & NHSHELL_MOD_SHIFT != 0;
            let field = self
                .docs
                .documents()
                .press_field(&self.engine, os, lp, count, extend)?;
            let held = Held::Field { field };
            self.active_drag = Some(Active { os, held });
            self.sync_chrome();
            return Some(self.dirty(os));
        }
        if self.covered(os) {
            return None;
        }
        // a dot in the text takes its own press
        if let Some(done) = self.press_dot(os, lp) {
            return Some(done);
        }
        // the debugger's column takes its own press
        if let Some((view, line)) = self.docs.documents().mark_at(os, lp)
            && let Some(file) = self.file_of_view(view)
            && let Ok(line) = u32::try_from(line)
        {
            self.toggle_breakpoint(Some(os), &file, line);
            return Some(self.dirty(os));
        }
        let held = match self.docs.documents().press_bar(os, lp) {
            Some((view, grab)) => {
                let n = self.docs.docs().view_number(view);
                Held::Thumb { view, n, grab }
            }
            // a control that lies in the text takes its own click
            None if self.docs.docs().press_at(os, lp).is_some() => {
                let press = self.docs.docs().press_at(os, lp);
                // a double click on a piece pastes it
                if press.is_some_and(|(cmd, _)| cmd.0 == "clipboard.choose") {
                    self.press_count(os, at, time_ns);
                }
                return None;
            }
            None => {
                let count = self.press_count(os, at, time_ns);
                let how = press_of(self.mods);
                let docs = self.docs.documents();
                let text = docs.press_text(&mut self.engine, os, lp, (count, how));
                let Some((view, held)) = text else {
                    let extend = how == mynd::Press::Extend;
                    let group = self.words_press(os, lp, count, extend)?;
                    let held = Held::Words { group, at };
                    self.active_drag = Some(Active { os, held });
                    self.sync_chrome();
                    return Some(self.dirty(os));
                };
                let docs = self.docs.documents();
                let n = docs.view_number(view);
                match held {
                    Ok(grip) => Held::Select { view, n, grip, at },
                    Err(asked) => return Some(self.too_many(&asked)),
                }
            }
        };
        let view = match held {
            Held::Thumb { view, .. } | Held::Select { view, .. } => view,
            Held::Workbench(_)
            | Held::Words { .. }
            | Held::Field { .. }
            | Held::Title { .. }
            | Held::Given => {
                return None;
            }
        };
        self.active_drag = Some(Active { os, held });
        self.work_in(os, view);
        self.sync_chrome();
        Some(self.dirty(os))
    }

    /// Which press in a row the press at AT in window OS is: 1, 2 or 3, and 1 again. A press with no time (the
    /// compositor gave none) is always a first one.
    pub(crate) fn press_count(&mut self, os: u64, at: WindowPos, time_ns: u64) -> u32 {
        // two presses this close in time and place (the window's logical px) are one gesture
        let (within, near) = (self.fixed.double_click_ns, self.fixed.double_click_px);
        let count = match self.presses.get(&os) {
            Some(p)
                if time_ns != 0
                    && time_ns.saturating_sub(p.time_ns) <= within
                    && (at.x - p.at.x).abs() <= near
                    && (at.y - p.at.y).abs() <= near =>
            {
                p.count % 3 + 1
            }
            _ => 1,
        };
        self.presses.insert(os, Press { time_ns, at, count });
        count
    }

    /// The group that shows view VIEW is the one worked in: the commands and the status bar act on its file.
    fn work_in(&mut self, os: u64, view: Obj<ViewModel>) {
        let Some(tab) = self.tab_of_view(view) else {
            return;
        };
        self.work_in_tab(os, tab);
    }

    /// What window OS holds of a file's view or of its own frame is let go: the pointer left (the release never comes
    /// then: the desktop has the pointer while it moves the window), or the window is closed.
    pub(crate) fn end_view_drag(&mut self, os: u64) {
        let ends = |a: &Active| a.os == os && !matches!(a.held, Held::Workbench(_));
        if self.active_drag.as_ref().is_some_and(ends) {
            self.active_drag = None;
        }
    }

    /// The pointer moved to AT: a live divider resize applies at once (one per call), and a held thumb moves its view.
    /// Only the state moves: the next frame draws all the moves that came before it.
    pub fn pointer_move(&mut self, os: u64, at: WindowPos) -> Changed {
        // the hover link: the markup pane decorates the line of the block under the pointer (`App::hover_link`)
        self.hover = self.hover_site(os, at);
        // the row or button under the pointer gets the hover surface
        let (x, y) = self.lp_at(os, at);
        // a menu lies over all of the window
        if let Some(got) = self.menu_moved(os, (x, y)) {
            return got;
        }
        // a stopped program's value at the name under the pointer (`debug/hover.rs`)
        if self.active_drag.is_none() {
            self.debug_pointer(os, (x, y));
        }
        let hovered = if self.docs.documents().hover(os, Some((x, y))) {
            self.dirty(os)
        } else {
            Changed::Nothing
        };
        // a drag over a terminal is the terminal's
        if let Some(got) = self.term_motion(os, at) {
            return if got == Changed::Nothing {
                hovered
            } else {
                got
            };
        }
        let Some(mut a) = self.active_drag.take() else {
            return hovered;
        };
        if a.os != os {
            self.active_drag = Some(a);
            return Changed::Nothing;
        }
        if self.leaves(os, &a.held, at)
            && let Held::Workbench(drag) = a.held
        {
            return self.carry_away(os, drag);
        }
        match &mut a.held {
            Held::Workbench(drag) => {
                let cards = self.card_rects(os);
                let snap = self.workbench.snapshot(&mut self.engine);
                let draft = smidja::WorkbenchRead::read(&snap);
                let (x, y) = self.scale_of(os).pixel(at);
                drag.motion(&draft, &cards, x.0, y.0);
                let live = drag.take_live();
                let mut marked = false;
                if drag.tab().is_some() && drag.started() {
                    marked = self.aim(os, drag, at).1;
                }
                self.active_drag = Some(a);
                match live {
                    Some(cmd) => self.run_drop(os, &cmd),
                    None if marked => self.all_dirty(),
                    None => Changed::Nothing,
                }
            }
            &mut Held::Thumb { view, n, grab } => {
                let docs = self.docs.documents();
                // the view is closed: the drag ends with it
                if docs.view_number(view) != n {
                    return hovered;
                }
                let moved = docs.drag_thumb(view, grab, (x, y));
                self.active_drag = Some(a);
                if moved { self.dirty(os) } else { hovered }
            }
            Held::Select {
                view,
                n,
                grip,
                at: last,
            } => {
                let (view, n, grip) = (*view, *n, *grip);
                *last = at;
                let docs = self.docs.documents();
                if docs.view_number(view) != n {
                    return hovered;
                }
                let changed = docs.drag_text(&mut self.engine, view, grip, (x, y));
                self.active_drag = Some(a);
                match changed {
                    Ok(true) => {
                        self.sync_chrome();
                        return self.dirty(os);
                    }
                    Ok(false) => {}
                    Err(asked) => return self.too_many(&asked),
                }
                // with no frame on its way, the first step beyond an edge is made here
                if self.idle(os) {
                    let stepped = self.drag_tick(os);
                    if stepped != Changed::Nothing {
                        return stepped;
                    }
                }
                hovered
            }
            Held::Words { group, at: last } => {
                *last = at;
                let docs = self.docs.documents();
                let changed = docs.drag_words(os, group, (x, y));
                self.active_drag = Some(a);
                if changed {
                    return self.dirty(os);
                }
                if self.idle(os) {
                    let stepped = self.drag_tick(os);
                    if stepped != Changed::Nothing {
                        return stepped;
                    }
                }
                hovered
            }
            &mut Held::Field { field } => {
                self.docs
                    .documents()
                    .drag_field(&self.engine, field, (x, y));
                self.active_drag = Some(a);
                self.dirty(os)
            }
            &mut Held::Title { from } => {
                self.active_drag = Some(a);
                self.title_dragged(os, from, at).unwrap_or(hovered)
            }
            Held::Given => {
                self.active_drag = Some(a);
                hovered
            }
        }
    }

    /// A drag of a selection whose pointer is beyond its view goes one step: once for each frame callback of window
    /// OS, so it needs no timer. At an end of the text nothing moves, and no further frame is asked for.
    pub(crate) fn drag_tick(&mut self, os: u64) -> Changed {
        if let Some(Active {
            os: of,
            held: Held::Words { group, at },
        }) = &self.active_drag
            && *of == os
        {
            let (group, at) = (group.clone(), self.lp_at(os, *at));
            let docs = self.docs.documents();
            if docs.scroll_words(&mut self.engine, os, &group, at) {
                return self.dirty(os);
            }
            return Changed::Nothing;
        }
        let Some(&Held::Select { view, n, grip, at }) = self
            .active_drag
            .as_ref()
            .filter(|a| a.os == os)
            .map(|a| &a.held)
        else {
            return Changed::Nothing;
        };
        let lp = self.lp_at(os, at);
        let docs = self.docs.documents();
        if docs.view_number(view) != n {
            return Changed::Nothing;
        }
        match docs.scroll_beyond(&mut self.engine, view, grip, lp) {
            Ok(true) => {}
            Ok(false) => return Changed::Nothing,
            Err(asked) => return self.too_many(&asked),
        }
        self.sync_chrome();
        self.dirty(os)
    }

    /// The primary button went up at AT: the drag ends in its one command. True in the answer's `Changed` when a drag
    /// started (the release is no click then).
    pub fn pointer_release(&mut self, os: u64, at: WindowPos) -> Option<Changed> {
        let a = self.active_drag.take()?;
        if a.os != os {
            return None;
        }
        let drag = match a.held {
            Held::Workbench(drag) => drag,
            Held::Words { group, .. } => return Some(self.page_released(os, &group)),
            Held::Thumb { .. } | Held::Select { .. } => {
                return Some(Changed::Nothing);
            }
            Held::Title { .. } | Held::Field { .. } => return None,
            Held::Given => {
                self.frame_released(os);
                return Some(Changed::Nothing);
            }
        };
        if !drag.started() {
            return None;
        }
        let over = self.over(os, at);
        let cards = self.card_rects(os);
        let snap = self.workbench.snapshot(&mut self.engine);
        let draft = smidja::WorkbenchRead::read(&snap);
        let (x, y) = self.scale_of(os).pixel(at);
        let cmd = drag.end(&draft, &cards, &over, x.0, y.0);
        self.forget_tab_drag();
        Some(match cmd {
            Some(DropCommand::TabMove {
                tab,
                target: smidja::MoveTarget::NewOsWindow,
            }) => self.tear_out(os, tab),
            Some(c) => self.run_drop(os, &c),
            None => Changed::Nothing,
        })
    }

    /// What a drag ends in, as one intent.
    pub(crate) fn run_drop(&mut self, os: u64, cmd: &DropCommand) -> Changed {
        let done = self.intent_keeping_text(os, |d, w| match cmd {
            DropCommand::TabMove { tab, target } => {
                d.move_tab(*tab, *target, Origin::User).map(|_| ())
            }
            DropCommand::SplitResize { path, weights } => {
                d.resize_split(w, path, weights, Origin::User).map(|_| ())
            }
            DropCommand::RegionResize { region, size } => {
                d.resize(w, *region, *size, Origin::User).map(|_| ())
            }
        });
        match done {
            Ok(()) => self.all_dirty(),
            Err(r) => {
                tracing::debug!("a drop was refused: {r}");
                Changed::Nothing
            }
        }
    }
}

/// What a press on a text does with the shell's modifiers MODS held.
fn press_of(mods: u32) -> mynd::Press {
    let shift = mods & NHSHELL_MOD_SHIFT != 0;
    let alt = mods & (NHSHELL_MOD_ALT | NHSHELL_MOD_META) != 0;
    match (shift, alt) {
        (false, false) => mynd::Press::One,
        (false, true) => mynd::Press::Add,
        (true, false) => mynd::Press::Extend,
        (true, true) => mynd::Press::Columns,
    }
}
