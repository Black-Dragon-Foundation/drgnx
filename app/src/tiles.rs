//! The tiles of a window: split, move, swap, stack, full size, resize, and a second window for the project
//! (docs/guide/tiles.md). The layout has one owner, `smidja`: each command here is one intent. What this module keeps is
//! only a mode that lasts until a key: resize, the letters, and an Escape that did nothing.

pub(crate) mod drag;
mod layouts;
mod switcher;

use lykill::{KeyCode, KeyEvent, Named};
use serde_json::json;
use smidja::{
    Dir, Dir4, Draft, FocusTarget, GroupId, MoveTarget, Origin, Refusal, Region, Side,
    WorkbenchRead as _,
};

use crate::chrome::LayerKind;
use crate::frame::{App, Changed, WindowAct};

/// The setting: how far a border moves at one press of an arrow in resize mode, in logical pixels.
const STEP: &str = "tiles.resize-step";

bod::command! {
    id: "tile.split-right",
    title: "Split the tile to the right",
    doc: "Make a second tile to the right of this one. The tab that shows goes there; a single file shows in both.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::Window, 3, 1).short("Split right"),
    handler: |_cx, _args| Ok(json!({ "tile": "split-right" })),
}

bod::command! {
    id: "tile.split-down",
    title: "Split the tile downwards",
    doc: "Make a second tile under this one. The tab that shows goes there; a single file shows in both.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::Window, 3, 2).short("Split down"),
    handler: |_cx, _args| Ok(json!({ "tile": "split-down" })),
}

bod::command! {
    id: "tile.close",
    title: "Close the tile",
    doc: "Close this tile and its tabs. \"Open the closed tab again\" brings a tab back. The last tile stays.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::Window, 3, 3).short("Close the tile"),
    handler: |_cx, _args| Ok(json!({ "tile": "close" })),
}

bod::command! {
    id: "tile.unstack",
    title: "Move the tab to a tile of its own",
    doc: "Take the tab that shows out of its stack and give it a tile to the right.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::Window, 3, 11).short("Give the tab its own tile"),
    handler: |_cx, _args| Ok(json!({ "tile": "unstack" })),
}

bod::command! {
    id: "tile.full-size",
    title: "Show the tile at full size",
    doc: "Show this tile alone in the window. Run it again to bring the other tiles back as they were.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::Window, 3, 4).short("Full size"),
    handler: |_cx, _args| Ok(json!({ "tile": "full-size" })),
}

bod::command! {
    id: "tile.resize",
    title: "Resize the tiles with the arrows",
    doc: "Move the borders of this tile with the arrows, a step for each press. Escape, Enter or any other key ends it.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::Window, 3, 5).short("Resize"),
    handler: |_cx, _args| Ok(json!({ "tile": "resize" })),
}

bod::command! {
    id: "tile.restore-layout",
    title: "Bring back the arrangement before",
    doc: "Put the tiles of this window back as they were before the last change of the arrangement.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::Window, 3, 10).short("Bring back the arrangement before"),
    handler: |_cx, _args| Ok(json!({ "tile": "restore-layout" })),
}

bod::command! {
    id: "tile.switcher",
    title: "Go to a tile by its letter",
    doc: "Put a letter on each tile of each window. The letter goes there; Shift and the letter swaps the two tiles; the arrows choose and Enter goes there; Escape closes.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::Window, 3, 6).short("Go to a tile"),
    handler: |_cx, _args| Ok(json!({ "tile": "switcher" })),
}

bod::command! {
    id: "tile.focus-left",
    title: "Go to the tile at the left",
    doc: "Give the keys to the tile or the side at the left.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "tile": "focus-left" })),
}

bod::command! {
    id: "tile.focus-right",
    title: "Go to the tile at the right",
    doc: "Give the keys to the tile or the side at the right.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "tile": "focus-right" })),
}

bod::command! {
    id: "tile.focus-up",
    title: "Go to the tile above",
    doc: "Give the keys to the tile above.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "tile": "focus-up" })),
}

bod::command! {
    id: "tile.focus-down",
    title: "Go to the tile below",
    doc: "Give the keys to the tile or the panel below.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "tile": "focus-down" })),
}

bod::command! {
    id: "tile.move-left",
    title: "Move the tab to the tile at the left",
    doc: "Move the tab that shows into the tile at the left.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "tile": "move-left" })),
}

bod::command! {
    id: "tile.move-right",
    title: "Move the tab to the tile at the right",
    doc: "Move the tab that shows into the tile at the right.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "tile": "move-right" })),
}

bod::command! {
    id: "tile.move-up",
    title: "Move the tab to the tile above",
    doc: "Move the tab that shows into the tile above.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "tile": "move-up" })),
}

bod::command! {
    id: "tile.move-down",
    title: "Move the tab to the tile below",
    doc: "Move the tab that shows into the tile below.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "tile": "move-down" })),
}

bod::command! {
    id: "tile.swap-left",
    title: "Swap with the tile at the left",
    doc: "This tile and the one at the left change places.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "tile": "swap-left" })),
}

bod::command! {
    id: "tile.swap-right",
    title: "Swap with the tile at the right",
    doc: "This tile and the one at the right change places.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "tile": "swap-right" })),
}

bod::command! {
    id: "tile.swap-up",
    title: "Swap with the tile above",
    doc: "This tile and the one above change places.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "tile": "swap-up" })),
}

bod::command! {
    id: "tile.swap-down",
    title: "Swap with the tile below",
    doc: "This tile and the one below change places.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "tile": "swap-down" })),
}

bod::command! {
    id: "tile.stack-left",
    title: "Stack onto the tile at the left",
    doc: "Put the tabs of this tile into the tile at the left, and close this one.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "tile": "stack-left" })),
}

bod::command! {
    id: "tile.stack-right",
    title: "Stack onto the tile at the right",
    doc: "Put the tabs of this tile into the tile at the right, and close this one.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "tile": "stack-right" })),
}

bod::command! {
    id: "tile.stack-up",
    title: "Stack onto the tile above",
    doc: "Put the tabs of this tile into the tile above, and close this one.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "tile": "stack-up" })),
}

bod::command! {
    id: "tile.stack-down",
    title: "Stack onto the tile below",
    doc: "Put the tabs of this tile into the tile below, and close this one.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "tile": "stack-down" })),
}

bod::command! {
    id: "tile.layout-save",
    title: "Save the layout of the tiles",
    doc: "Keep the arrangement of this window's tiles, with no tab in it, as the next of \"Layout 1\", \"Layout 2\", …",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::Window, 3, 8).short("Save the layout"),
    handler: |_cx, _args| Ok(json!({ "tile": "layout-save" })),
}

bod::command! {
    id: "tile.layout-next",
    title: "Go to the next saved layout",
    doc: "Arrange the tiles of this window as the next saved layout says. Your tabs stay.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::Window, 3, 7).short("Next layout"),
    handler: |_cx, _args| Ok(json!({ "tile": "layout-next" })),
}

bod::command! {
    id: "tile.layout-delete",
    title: "Delete this saved layout",
    doc: "Forget the saved layout that this window shows. The tiles stay as they are.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::Window, 3, 9).short("Delete this saved layout"),
    handler: |_cx, _args| Ok(json!({ "tile": "layout-delete" })),
}

bod::command! {
    id: "tile.to-window",
    title: "Move the tab to another window",
    doc: "Move the tab that shows into the next window; with one window, into a new one.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::Window, 2, 3).short("Move the tab to another window"),
    handler: |_cx, _args| Ok(json!({ "tile": "to-window" })),
}

bod::command! {
    id: "window.new-for-project",
    title: "New window for this project",
    doc: "Open a second window on the project of this one. The two share the files and the unsaved text; each has its own tiles.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::Window, 2, 2).short("New window"),
    handler: |_cx, _args| Ok(json!({ "window": "new" })),
}

/// The modes of the tiles. `App::tiles` is its one owner.
#[derive(Default)]
pub(crate) struct Tiles {
    /// The window in resize mode, and whether the arrangement before it is in the layout undo.
    resize: Option<(u64, bool)>,
    /// The letters on the tiles, while they show.
    letters: Option<switcher::Letters>,
    /// The window where an Escape did nothing: a second one there shows the letters.
    escaped: Option<u64>,
    /// The tab that goes into the window that is being made.
    carried: Option<smidja::TabId>,
    /// The tab that the desktop carries between windows ([`drag`]).
    dragged: Option<drag::Dragged>,
    /// The tile that a drop of the dragged tab goes to, and what its mark says.
    mark: Option<(GroupId, Option<Side>)>,
    /// The window and the tab that the middle button went down on.
    middle: Option<(u64, smidja::TabId)>,
}

/// Whether the command ID is one of the tiles.
pub(crate) fn is_tile(id: &str) -> bool {
    id.starts_with("tile.") || id == "window.new-for-project"
}

fn direction(word: &str) -> Option<Dir4> {
    Some(match word {
        "left" => Dir4::Left,
        "right" => Dir4::Right,
        "up" => Dir4::Up,
        "down" => Dir4::Down,
        _ => return None,
    })
}

impl App {
    /// Run the tile command ID in window OS.
    pub(crate) fn tile_command(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        id: &str,
    ) -> villa::Result<Changed> {
        if id == "window.new-for-project" {
            return Ok(self.shell_act(os, WindowAct::NewWindow));
        }
        let what = id.trim_start_matches("tile.");
        self.tiles.escaped = None;
        match what {
            "switcher" => return self.open_letters(os),
            "layout-save" => return self.save_layout(b, os),
            "layout-next" => {
                self.end_tiles();
                return self.next_layout(os);
            }
            "layout-delete" => return self.delete_layout(b, os),
            "to-window" => return self.tab_to_window(os),
            "resize" => {
                if self.tiles_of(os) < 2 {
                    return Err(villa::Error::refused(
                        "There is one tile: nothing to resize.",
                    ));
                }
                self.tiles.resize = Some((os, false));
                self.sync_chrome();
                return Ok(self.all_dirty());
            }
            _ => {}
        }
        self.end_tiles();
        let user = Origin::User;
        self.intent(os, |d, w| {
            let g = d
                .window(w)
                .map(|x| x.center.active_group)
                .ok_or_else(|| Refusal::new("There is no such window."))?;
            match what {
                "split-right" => d.split(g, Side::Right, user).map(drop),
                "split-down" => d.split(g, Side::Down, user).map(drop),
                "close" => d.close_group(g, user).map(drop),
                "unstack" => {
                    if d.group(g).is_none_or(|x| x.tabs.len() < 2) {
                        return Err(Refusal::new("This tile has one tab."));
                    }
                    d.split(g, Side::Right, user).map(drop)
                }
                "full-size" => d.full_size(w, user).map(drop),
                "restore-layout" => d.restore_previous_layout(w, user).map(drop),
                other => {
                    let (verb, word) = other
                        .split_once('-')
                        .ok_or_else(|| Refusal::new("There is no such command of the tiles."))?;
                    let dir = direction(word)
                        .ok_or_else(|| Refusal::new("There is no such direction."))?;
                    match verb {
                        "focus" => d.focus_dir(w, dir, user).map(drop),
                        "swap" => d.swap(g, dir, user).map(drop),
                        "stack" => d.stack(g, dir, user).map(drop),
                        _ => {
                            let tab = d
                                .group(g)
                                .and_then(|x| x.active)
                                .ok_or_else(|| Refusal::new("This tile has no tab."))?;
                            let to = d
                                .beside(w, g, dir)
                                .ok_or_else(|| Refusal::new("There is no tile there."))?;
                            d.move_tab(tab, MoveTarget::Group(to), user).map(drop)
                        }
                    }
                }
            }
        })
        .map_err(|r| villa::Error::refused(r.to_string()))?;
        self.keys_follow_tile(os);
        Ok(self.all_dirty())
    }

    /// Move the tab that shows in window OS into the next window; with one window, into a new one.
    fn tab_to_window(&mut self, os: u64) -> villa::Result<Changed> {
        self.end_tiles();
        let tab = self.tile_tab(os);
        let tab = tab.ok_or_else(|| villa::Error::refused("This tile has no tab."))?;
        let windows: Vec<u64> = self.window_ids().into_iter().collect();
        let next = windows
            .iter()
            .position(|x| *x == os)
            .map(|i| windows[(i + 1) % windows.len()])
            .filter(|x| *x != os);
        match next {
            Some(to) => self.put_tab(os, to, tab),
            None => {
                self.tiles.carried = Some(tab);
                Ok(self.shell_act(os, WindowAct::NewWindow))
            }
        }
    }

    /// The tab that shows in the active tile of window OS.
    fn tile_tab(&mut self, os: u64) -> Option<smidja::TabId> {
        let g = self.active_tile(os)?;
        let snap = self.workbench.snapshot(&mut self.engine);
        snap.read().group(g).and_then(|x| x.active)
    }

    /// Move TAB of window FROM into the active tile of window TO, which gets the keys.
    fn put_tab(&mut self, from: u64, to: u64, tab: smidja::TabId) -> villa::Result<Changed> {
        let group = self
            .active_tile(to)
            .ok_or_else(|| villa::Error::invalid("There is no such window."))?;
        self.intent(from, |d, _| {
            d.move_tab(tab, MoveTarget::Group(group), Origin::User)
                .map(drop)
        })
        .map_err(|r| villa::Error::refused(r.to_string()))?;
        self.keys_follow_tile(to);
        self.shell_act(to, WindowAct::Activate(None));
        Ok(self.all_dirty())
    }

    /// Window TO, made just now by window FROM, is there: it takes the tab that waits for it.
    pub(crate) fn window_came(&mut self, from: u64, to: u64) {
        let Some(tab) = self.tiles.carried.take() else {
            return;
        };
        if let Err(e) = self.put_tab(from, to, tab) {
            self.command_failed_in(from, "tile.to-window", &e);
        }
    }

    /// How many tiles the centre of window OS has.
    fn tiles_of(&mut self, os: u64) -> usize {
        let Some(&w) = self.wins.get(&os) else {
            return 0;
        };
        let snap = self.workbench.snapshot(&mut self.engine);
        snap.read().groups(w).len()
    }

    /// The keys go where the layout's focus is now: to the text of the active tile, to the view of the left panel, to
    /// the Agents panel at the right, or to the bottom panel; a drawer of a narrow window is its side.
    pub(crate) fn keys_follow_tile(&mut self, os: u64) {
        let Some(&w) = self.wins.get(&os) else {
            return;
        };
        let (region, view, tab) = {
            let snap = self.workbench.snapshot(&mut self.engine);
            let draft = snap.read();
            let Some(win) = draft.window(w) else {
                return;
            };
            let region = draft.side_overlay(w).or(match *win.focus.base() {
                smidja::Focus::Left => Some(Region::Left),
                smidja::Focus::Right => Some(Region::Right),
                smidja::Focus::Bottom => Some(Region::Bottom),
                _ => None,
            });
            let place = win.left.place.as_deref();
            let view = place
                .and_then(|p| draft.kinds().place(p))
                .and_then(|p| p.view.clone());
            let tab = match region {
                Some(Region::Bottom) => win.bottom.active,
                _ => draft.group(win.center.active_group).and_then(|g| g.active),
            };
            (region, view, tab)
        };
        match (region, view) {
            (Some(Region::Left), Some(view)) => self.docs.documents().want_list(os, &view),
            (Some(Region::Right), _) => self.keys_to_agents(os),
            _ => self.keys_to(os, tab),
        }
    }

    /// `focus.next` and `focus.previous`: the keys go to the next part of window OS (BACK: the one before), the
    /// Explorer, each tile, the Agents panel and the bottom panel. In what lies over the window, and in a window with
    /// one part only, they walk its controls.
    pub(crate) fn focus_part(&mut self, os: u64, back: bool) -> Changed {
        let drawer = matches!(
            self.docs.layer(os),
            Some((LayerKind::Drawer | LayerKind::LeftDrawer, _))
        );
        if (!self.docs.documents().has_overlay(os) || drawer) && self.cycle_parts(os, back) {
            self.keys_follow_tile(os);
        } else {
            self.docs.documents().walk_focus(os, back);
        }
        self.all_dirty()
    }

    /// The layout's focus goes to the next part of window OS; false when there is no other one.
    fn cycle_parts(&mut self, os: u64, back: bool) -> bool {
        // the layout hears first where the keys are
        let in_panel = self.agents_have_keys(os);
        let mut moved = false;
        let done = self.intent(os, |d, w| {
            if in_panel {
                d.focus(w, FocusTarget::Region(Region::Right), Origin::User)?;
            }
            let at = |d: &Draft| (d.focus_of(w).map(|f| f.base().clone()), d.side_overlay(w));
            let before = at(d);
            let dir = if back { Dir::Prev } else { Dir::Next };
            d.cycle_region(w, dir, Origin::User)?;
            moved = at(d) != before;
            Ok(())
        });
        if let Err(e) = done {
            tracing::debug!("the keys stay in their part: {e}");
        }
        moved
    }

    /// The mark on the focused tile of window OS: resize mode, or full size; empty: none. FULL: the window shows one of
    /// ALL tiles.
    pub(crate) fn tile_mark(&self, os: u64, full: bool, all: usize) -> String {
        if self.tiles.resize.is_some_and(|(at, _)| at == os) {
            return "Resize \u{b7} Esc".to_owned();
        }
        if !full {
            return String::new();
        }
        let key = self.chord_of("tile.full-size");
        let back = if key.is_empty() {
            String::new()
        } else {
            format!(" \u{b7} {key} back")
        };
        format!("Full size \u{b7} 1 of {all}{back}")
    }

    /// End resize mode and the letters; whether one of them was there.
    pub(crate) fn end_tiles(&mut self) -> bool {
        let resize = self.tiles.resize.take().is_some();
        let letters = self.end_letters();
        if resize && !letters {
            self.sync_chrome();
        }
        resize || letters
    }

    /// The key EV in window OS, when a mode of the tiles takes it.
    pub(crate) fn tile_key(&mut self, os: u64, ev: KeyEvent) -> Option<Changed> {
        if let Some(got) = self.drag_key(os, ev) {
            return Some(got);
        }
        if self.tiles.letters.is_some() {
            return Some(self.letter_key(os, ev));
        }
        let (at, recorded) = self.tiles.resize?;
        if at != os {
            self.end_tiles();
            return None;
        }
        let dir = match ev.key {
            KeyCode::Named(Named::Left) => Dir4::Left,
            KeyCode::Named(Named::Right) => Dir4::Right,
            KeyCode::Named(Named::Up) => Dir4::Up,
            KeyCode::Named(Named::Down) => Dir4::Down,
            KeyCode::Named(Named::Escape | Named::Enter) => {
                self.end_tiles();
                return Some(self.all_dirty());
            }
            _ => {
                // the key does what it does, after the mode
                self.end_tiles();
                return None;
            }
        };
        let step = match self.settings().get::<i64>(STEP) {
            Ok(px) => u32::try_from(px).unwrap_or(8),
            Err(e) => {
                tracing::warn!("{STEP}: {e}");
                8
            }
        };
        let moved = self.intent(os, |d, w| {
            d.nudge(w, dir, step, !recorded, Origin::User).map(drop)
        });
        Some(match moved {
            Ok(()) => {
                self.tiles.resize = Some((os, true));
                self.all_dirty()
            }
            Err(r) => {
                let e = villa::Error::refused(r.to_string());
                self.command_failed_in(os, "tile.resize", &e)
            }
        })
    }

    /// An Escape in window OS did nothing (GOT): the second one there shows the letters. Every other key forgets the first.
    pub(crate) fn tile_escape(&mut self, os: u64, escape: bool, got: Changed) -> Changed {
        if !escape || got != Changed::Nothing {
            self.tiles.escaped = None;
            return got;
        }
        if self.tiles.escaped.replace(os) != Some(os) {
            return got;
        }
        self.tiles.escaped = None;
        self.open_letters(os)
            .unwrap_or_else(|e| self.command_failed_in(os, "tile.switcher", &e))
    }

    /// The group of the focused tile of window OS.
    pub(crate) fn active_tile(&mut self, os: u64) -> Option<GroupId> {
        let w = *self.wins.get(&os)?;
        let snap = self.workbench.snapshot(&mut self.engine);
        let draft = snap.read();
        draft.window(w).map(|x| x.center.active_group)
    }
}
