//! Drags in a window: a tab dropped on a card, a dock or a split divider dragged. `smidja` holds the rules
//! ([`smidja::Drag`]); this module says what is under the pointer from the documents' last frame ([`Documents::hit`],
//! [`Documents::press_at`]) and where the cards are ([`Documents::placed`]), and runs the one command a drag ends in as
//! an intent. [`App::pointer_press`], [`App::pointer_move`] and [`App::pointer_release`] are the whole path.

use kvardi::Lp;
use smidja::{Card, CardId, Cards, Drag, DropCommand, GroupId, Origin, Over, Region, TabId, Zone};

use crate::frame::{App, Changed};
use crate::models::workbench::{Group, Tab};

/// The command a click on a tab runs: a press on it is the start of a drag, never a control.
const TAB: &str = "tab.activate";

/// A drag that started in OS window `os`.
pub(crate) struct Active {
    os: u64,
    drag: Drag,
}

impl App {
    /// The pointer's px in the window's units, as the documents' logical px.
    pub(crate) fn lp_at(&self, os: u64, at: (f32, f32)) -> (Lp, Lp) {
        let k = self.pointer_per_lp(os);
        (Lp(at.0 / k), Lp(at.1 / k))
    }

    /// How many pointer px one logical px of the documents is (the zoom over the output's scale).
    fn pointer_per_lp(&self, os: u64) -> f32 {
        let s = self.displays.scale(os).unwrap_or_default();
        s.effective() / s.output
    }

    /// What the documents of window OS found at the pointer AT.
    fn over(&mut self, os: u64, at: (f32, f32)) -> Over {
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
            let (x, y) = (at.0.round() as i32, at.1.round() as i32);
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

    /// Where the cards of window OS are, in pointer px (the left and right docks by their header's object).
    fn card_rects(&mut self, os: u64) -> Cards {
        let k = self.pointer_per_lp(os);
        let size = self.windows.get(&os).map_or((0, 0), |w| w.size);
        let mut out = Cards {
            scale: k,
            width: size.0,
            height: size.1,
            cards: Vec::new(),
        };
        let docs = self.docs.docs();
        let Some(root) = self.docs.window_root(os).and_then(|r| docs.root(r)) else {
            return out;
        };
        let snap = self.workbench.snapshot(&mut self.engine);
        let (left, right) = (
            self.chrome.left().obj().erase(),
            self.chrome.right().obj().erase(),
        );
        let px = |v: Lp| (v.0 * k).round() as i32;
        for card in docs.find(root, "card") {
            let Some(p) = docs.placed(card) else { continue };
            let Some(shown) = docs.children(card).into_iter().find_map(|c| docs.object(c)) else {
                continue;
            };
            let id = if let Some(g) = shown.downcast::<Group>().and_then(|g| snap.group_id(g)) {
                CardId::Group(GroupId(g))
            } else if shown == left {
                CardId::Region(Region::Left)
            } else if shown == right {
                CardId::Region(Region::Right)
            } else {
                continue;
            };
            out.cards.push(Card {
                key: id,
                rect: smidja::Rect {
                    x: px(p.rect.x),
                    y: px(p.rect.y),
                    w: px(p.rect.w),
                    h: px(p.rect.h),
                },
            });
        }
        out
    }

    /// The primary button went down at AT in window OS: a press on a tab or a divider may become a drag.
    pub fn pointer_press(&mut self, os: u64, at: (f32, f32)) {
        self.active_drag = None;
        // the palette lies over the window: nothing under it is dragged
        if self.palette.at == Some(os) {
            return;
        }
        let Some(&w) = self.wins.get(&os) else { return };
        let over = self.over(os, at);
        let cards = self.card_rects(os);
        let snap = self.workbench.snapshot(&mut self.engine);
        let draft = smidja::WorkbenchRead::read(&snap);
        let (x, y) = (at.0.round() as i32, at.1.round() as i32);
        if let Some(drag) = draft.drag_begin(w, &cards, &over, x, y) {
            self.active_drag = Some(Active { os, drag });
        }
    }

    /// The pointer moved to AT: a live divider resize applies at once (one per call).
    pub fn pointer_move(&mut self, os: u64, at: (f32, f32)) -> Changed {
        // the hover link: the markup pane decorates the line of the block under the pointer (`App::hover_link`)
        self.hover = self.hover_site(os, at);
        // the row or button under the pointer gets the hover surface
        let (x, y) = self.lp_at(os, at);
        let hovered = if self.docs.documents().hover(os, Some((x, y))) {
            self.dirty(os)
        } else {
            Changed::Nothing
        };
        let Some(mut a) = self.active_drag.take() else {
            return hovered;
        };
        if a.os != os {
            self.active_drag = Some(a);
            return Changed::Nothing;
        }
        let cards = self.card_rects(os);
        let snap = self.workbench.snapshot(&mut self.engine);
        let draft = smidja::WorkbenchRead::read(&snap);
        a.drag
            .motion(&draft, &cards, at.0.round() as i32, at.1.round() as i32);
        let live = a.drag.take_live();
        self.active_drag = Some(a);
        match live {
            Some(cmd) => self.run_drop(os, &cmd),
            None => Changed::Nothing,
        }
    }

    /// The primary button went up at AT: the drag ends in its one command. True in the answer's `Changed` when a drag
    /// started (the release is no click then).
    pub fn pointer_release(&mut self, os: u64, at: (f32, f32)) -> Option<Changed> {
        let a = self.active_drag.take()?;
        if a.os != os || !a.drag.started() {
            return None;
        }
        let over = self.over(os, at);
        let cards = self.card_rects(os);
        let snap = self.workbench.snapshot(&mut self.engine);
        let draft = smidja::WorkbenchRead::read(&snap);
        let cmd = a.drag.end(
            &draft,
            &cards,
            &over,
            at.0.round() as i32,
            at.1.round() as i32,
        );
        Some(match cmd {
            Some(c) => self.run_drop(os, &c),
            None => Changed::Nothing,
        })
    }

    /// What a drag ends in, as one intent.
    fn run_drop(&mut self, os: u64, cmd: &DropCommand) -> Changed {
        let done = self.intent(os, |d, w| match cmd {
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
