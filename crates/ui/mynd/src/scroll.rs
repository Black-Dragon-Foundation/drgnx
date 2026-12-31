//! What the pointer's wheel and an app do to a list from outside a key: scroll the list under the pointer, forget a
//! group's selection, give a group's list the focus.

use kvardi::Lp;
use tafl::{AnyObj, Engine, Key};

use crate::block::{BlockId, Kind};
use crate::host::Documents;
use crate::keys::group_name;
use crate::layout::Anchor;

/// What a scroll at a point of a window moves.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Target {
    pub block: BlockId,
    /// The height of one of its lines, and of what it shows, logical px.
    pub line: f32,
    pub high: f32,
}

/// What a wheel or a touchpad asks of what is under the pointer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Wheel {
    /// Logical px (a touchpad); positive moves down the list.
    Px(f32),
    /// Rows (a wheel's steps).
    Rows(f32),
    /// Logical px to the side; only a text has lines that are wider than it.
    SidePx(f32),
    /// Columns to the side (a wheel's steps).
    SideCols(f32),
}

impl Documents {
    /// The windowed lists of group GROUP, in every document.
    fn lists_of(&self, group: &str) -> Vec<BlockId> {
        self.instances()
            .into_iter()
            .filter_map(|i| self.root(i))
            .flat_map(|root| self.tree.subtree(root))
            .filter(|b| {
                self.tree.get(*b).is_some_and(|n| {
                    matches!(n.kind, Kind::Each { windowed: true, .. })
                        && n.mods.group.as_deref() == Some(group)
                })
            })
            .collect()
    }

    /// Group GROUP has no selection any more, and its lists start at their first row.
    pub fn forget_selection(&mut self, group: &str) {
        for b in self.lists_of(group) {
            self.lay.anchors.remove(&b);
            self.lay.shows.remove(&b);
        }
        let of_group = format!("group {group}\0");
        self.inp
            .selection
            .retain(|name, _| !name.starts_with(&of_group));
    }

    /// Select the item with key K in the lists of group GROUP of window WINDOW, drawn or not.
    pub fn select_in_group(&mut self, window: u64, group: &str, k: Key) {
        self.inp.selection.insert(group_name(group, window), k);
    }

    /// The key that is selected in the lists of group GROUP of window WINDOW, whether a list is there or not.
    pub fn group_selection(&self, window: u64, group: &str) -> Option<Key> {
        let name = group_name(group, window);
        self.inp.selection.get(&name).copied()
    }

    /// The lists of group GROUP of window WINDOW have no selection.
    pub fn clear_group(&mut self, window: u64, group: &str) {
        self.inp.selection.remove(&group_name(group, window));
    }

    /// The list of group GROUP in window WINDOW takes the focus; whether there is one.
    pub fn focus_list(&mut self, window: u64, group: &str) -> bool {
        self.list_in_window(window, group)
            .is_some_and(|b| self.set_focus(window, b))
    }

    /// The item the user selected in the list of group GROUP in window WINDOW, while the list holds it.
    pub fn selected_item(&self, e: &mut Engine, window: u64, group: &str) -> Option<AnyObj> {
        let b = self.list_in_window(window, group)?;
        let Some(Kind::Each { list, .. }) = self.tree.get(b).map(|n| &n.kind) else {
            return None;
        };
        let list = *list;
        list.pull(e);
        let k = self.selection(e, b)?;
        list.index_now(e, k).and_then(|i| list.obj_now(e, i))
    }

    /// The item that the list of group GROUP in window WINDOW draws as selected: the one selected, else the first.
    pub fn chosen_item(&self, e: &mut Engine, window: u64, group: &str) -> Option<AnyObj> {
        self.selected_item(e, window, group).or_else(|| {
            let b = self.list_in_window(window, group)?;
            let Some(Kind::Each { list, .. }) = self.tree.get(b).map(|n| &n.kind) else {
                return None;
            };
            list.obj_now(e, 0)
        })
    }
    /// The row that the list of group GROUP in window WINDOW draws as selected (the one selected, else the first)
    /// stays selected, whatever rows the list gets next.
    pub fn keep_selection(&mut self, e: &mut Engine, window: u64, group: &str) {
        let Some(b) = self.list_in_window(window, group) else {
            return;
        };
        let Some(Kind::Each { list, .. }) = self.tree.get(b).map(|n| &n.kind) else {
            return;
        };
        let list = *list;
        list.pull(e);
        if let Some(k) = self.selection(e, b).or_else(|| list.key_now(e, 0)) {
            self.select(b, k);
        }
    }

    /// The selected row of the list of group GROUP in window WINDOW comes into view.
    pub fn reveal_selection(&mut self, e: &mut Engine, window: u64, group: &str) {
        let Some(b) = self.list_in_window(window, group) else {
            return;
        };
        let Some(Kind::Each { list, .. }) = self.tree.get(b).map(|n| &n.kind) else {
            return;
        };
        let list = *list;
        list.pull(e);
        if let Some(i) = self.selection(e, b).and_then(|k| list.index_now(e, k)) {
            self.reveal(e, b, i);
        }
    }

    /// The row, and the part of it, that is at the top of the list of group GROUP in window WINDOW. A list that is not there
    /// has the one that it is to start with; none: nobody scrolled it.
    pub fn list_top(&self, e: &mut Engine, window: u64, group: &str) -> Option<f32> {
        if let Some(row) = self.lay.starts.get(&group_name(group, window)) {
            return Some(*row);
        }
        let b = self.list_in_window(window, group)?;
        let a = self.lay.anchors.get(&b)?;
        let Some(Kind::Each { list, .. }) = self.tree.get(b).map(|n| &n.kind) else {
            return None;
        };
        list.pull(e);
        let row = list.index_now(e, a.key)? as f32;
        let high = self.lay.heights.get(&b).map_or(0.0, |h| h.get(a.key).0);
        Some(if high > 0.0 {
            (row - a.offset.0 / high).max(0.0)
        } else {
            row
        })
    }

    /// The list of group GROUP in window WINDOW has ROW, a row and the part of it, at its top. A list that is not there, or
    /// has no rows, starts so when it has them.
    pub fn start_list(&mut self, window: u64, group: &str, row: f32) {
        if row.is_finite() && row >= 0.0 {
            self.lay.starts.insert(group_name(group, window), row);
        }
    }

    /// The lists of window WINDOW that wait for their rows start where they were asked to ([`Documents::start_list`]).
    pub(crate) fn start_lists(&mut self, e: &mut Engine, window: u64) {
        if self.lay.starts.is_empty() {
            return;
        }
        let of_window = format!("\0{window}");
        let names: Vec<(String, f32)> = self
            .lay
            .starts
            .iter()
            .filter(|(name, _)| name.ends_with(&of_window))
            .map(|(name, row)| (name.clone(), *row))
            .collect();
        for (name, row) in names {
            let group = name
                .strip_prefix("group ")
                .and_then(|n| n.strip_suffix(&of_window))
                .unwrap_or_default();
            let Some(b) = self.list_in_window(window, group) else {
                continue;
            };
            let Some(Kind::Each { list, .. }) = self.tree.get(b).map(|n| &n.kind) else {
                continue;
            };
            let list = *list;
            list.pull(e);
            let Some(last) = list.len_now(e).checked_sub(1) else {
                continue;
            };
            let at = (row as usize).min(last);
            let part = if at as f32 <= row {
                row - at as f32
            } else {
                0.0
            };
            let line = self
                .lay
                .heights
                .get(&b)
                .map_or(crate::kit::size::TREE_ROW, |h| h.estimate().0);
            if let Some(key) = list.key_now(e, at) {
                let offset = Lp(-part.min(1.0) * line);
                self.scroll_to(b, Anchor { key, offset });
            }
            self.lay.starts.remove(&name);
        }
    }

    pub(crate) fn list_in_window(&self, window: u64, group: &str) -> Option<BlockId> {
        self.lists_of(group).into_iter().find(|b| {
            self.tree
                .get(*b)
                .and_then(|n| self.instance(n.key.instance))
                .is_some_and(|x| x.at.window == window)
        })
    }

    /// The list block that holds B as a row or in a row, and that row's key.
    pub(crate) fn row_of_block(&self, b: BlockId) -> Option<(BlockId, Key)> {
        let mut at = b;
        loop {
            let up = self.tree.get(at)?.parent?;
            if let Some(Kind::Each {
                windowed: true,
                items,
                ..
            }) = self.tree.get(up).map(|n| &n.kind)
            {
                return items
                    .iter()
                    .find(|(_, row)| *row == at)
                    .map(|(key, _)| (up, *key));
            }
            at = up;
        }
    }

    /// The text of the first field of document instance ROOT's blocks: what the user typed into it.
    pub fn input_text(&self, e: &Engine, root: BlockId) -> Option<String> {
        self.tree
            .subtree(root)
            .into_iter()
            .find_map(|b| match self.tree.get(b).map(|n| &n.kind) {
                Some(Kind::Input { state }) => Some(e.peek(*state)),
                _ => None,
            })
    }

    /// The first field of document instance ROOT's blocks says TEXT from now (the app clears it).
    pub fn set_input_text(&mut self, e: &mut Engine, root: BlockId, text: &str) {
        let state = self.tree.subtree(root).into_iter().find_map(|b| {
            match self.tree.get(b).map(|n| &n.kind) {
                Some(Kind::Input { state }) => Some(*state),
                _ => None,
            }
        });
        if let Some(state) = state {
            let text = text.to_owned();
            e.write(tafl::Origin::Model, |w| state.set(w, text));
        }
    }

    /// Move the list under AT in window WINDOW by BY; whether it moved (the next frame places its rows).
    /// What a scroll at AT of window WINDOW would move: a view of a text, or a list; none where nothing scrolls.
    pub fn scroll_target(&self, window: u64, at: (Lp, Lp)) -> Option<Target> {
        let hit = self.hit(window, at)?;
        let view = |b: &BlockId| Some((*b, self.view_at_block(*b)?));
        if let Some((block, v)) = hit.blocks.iter().find_map(view) {
            let (line, high) = self.view_sizes(v)?;
            return Some(Target { block, line, high });
        }
        let windowed = |b: &&BlockId| {
            let kind = self.tree.get(**b).map(|n| &n.kind);
            matches!(kind, Some(Kind::Each { windowed: true, .. }))
        };
        let b = *hit.blocks.iter().find(windowed)?;
        Some(Target {
            block: b,
            line: self.lay.heights.get(&b)?.estimate().0.max(1.0),
            high: self.lay.placed.get(&b)?.rect.h.0,
        })
    }

    pub fn wheel(&mut self, e: &mut Engine, window: u64, at: (Lp, Lp), by: Wheel) -> bool {
        let Some(hit) = self.hit(window, at) else {
            return false;
        };
        if let Some(v) = hit.blocks.iter().find_map(|b| self.view_at_block(*b)) {
            let (px, lines) = match by {
                Wheel::Px(px) => (px, 0.0),
                Wheel::Rows(n) => (0.0, n),
                Wheel::SidePx(px) => return self.wheel_across(v, px, 0.0),
                Wheel::SideCols(n) => return self.wheel_across(v, 0.0, n),
            };
            return self.wheel_view(v, px, lines);
        }
        let found = hit
            .blocks
            .iter()
            .find_map(|b| match self.tree.get(*b).map(|n| &n.kind) {
                Some(Kind::Each {
                    windowed: true,
                    list,
                    ..
                }) => Some((*b, *list)),
                _ => None,
            });
        let Some((b, list)) = found else {
            return false;
        };
        self.scroll_list(e, b, list, by)
    }

    /// A key on list B that is only read: it scrolls it by a line or by what is in view; whether K is such a key.
    pub(crate) fn read_key(&mut self, e: &mut Engine, b: BlockId, k: lykill::Named) -> bool {
        use lykill::Named;
        let Some(Kind::Each { list, .. }) = self.tree.get(b).map(|n| &n.kind) else {
            return false;
        };
        let list = *list;
        let line = crate::kit::size::CODE_LINE;
        let page = self.placed(b).map_or(line, |p| p.rect.h.0 - line).max(line);
        let far = 1.0e6;
        let by = match k {
            Named::Down => line,
            Named::Up => -line,
            Named::PageDown => page,
            Named::PageUp => -page,
            Named::End => far,
            Named::Home => -far,
            _ => return false,
        };
        self.scroll_list(e, b, list, Wheel::Px(by));
        true
    }

    /// The list of group GROUP in window WINDOW, which is only read, goes on by what is in its view; whether there is one.
    pub fn read_on(&mut self, e: &mut Engine, window: u64, group: &str) -> bool {
        self.list_in_window(window, group)
            .is_some_and(|b| self.read_key(e, b, lykill::Named::PageDown))
    }

    /// The list of group GROUP in window WINDOW, which follows its end, goes to it and stays there.
    pub fn go_to_end(&mut self, window: u64, group: &str) {
        self.inp.places.remove(&(window, group.to_owned()));
        if let Some(b) = self.list_in_window(window, group) {
            self.lay.loose.remove(&b);
            self.lay.shows.remove(&b);
            self.lay.anchors.remove(&b);
        }
    }

    /// Where the list of group GROUP in window WINDOW stands, when the user moved it away from the end that it follows.
    pub fn place_in_list(&self, window: u64, group: &str) -> Option<Anchor> {
        if let Some(waits) = self.inp.places.get(&(window, group.to_owned())) {
            return Some(*waits);
        }
        let b = self.list_in_window(window, group)?;
        self.lay.loose.contains(&b).then(|| self.anchor(b))?
    }

    /// The list of group GROUP in window WINDOW stands at A ([`Documents::place_in_list`]). A list that is not built yet
    /// stands there in its first frame.
    pub fn put_list_at(&mut self, window: u64, group: &str, a: Anchor) {
        match self.list_in_window(window, group) {
            Some(b) => self.scroll_to(b, a),
            None => {
                self.inp.places.insert((window, group.to_owned()), a);
            }
        }
    }

    /// The lists of window WINDOW that were waited for take their places, when they are built now.
    pub(crate) fn place_built_lists(&mut self, window: u64) {
        let waits: Vec<String> = self
            .inp
            .places
            .keys()
            .filter(|(of, _)| *of == window)
            .map(|(_, group)| group.clone())
            .collect();
        for group in waits {
            if let Some(b) = self.list_in_window(window, &group)
                && let Some(a) = self.inp.places.remove(&(window, group))
            {
                self.scroll_to(b, a);
            }
        }
    }

    /// Move the rows LIST of list block B by BY; whether they moved.
    pub(crate) fn scroll_list(
        &mut self,
        e: &mut Engine,
        b: BlockId,
        list: tafl::AnyList,
        by: Wheel,
    ) -> bool {
        list.pull(e);
        let len = list.len_now(e);
        let Some(heights) = self.lay.heights.get(&b) else {
            return false;
        };
        let Some(room) = self.lay.placed.get(&b).map(|p| p.rect.h.0) else {
            return false;
        };
        let est = heights.estimate().0.max(1.0);
        let held = self.lay.held(e, b, list);
        let h = |i: usize| {
            list.key_now(e, i)
                .map_or(est, |k| heights.get(k).0)
                .max(1.0)
        };
        // one position said one way: the row that stands at the top and how far above the top it starts
        let at_top = |mut a: usize, mut off: f32| {
            while off > 0.0 && a > 0 {
                a -= 1;
                off -= h(a);
            }
            while a + 1 < len && off <= -h(a) {
                off += h(a);
                a += 1;
            }
            if a == 0 {
                off = off.min(0.0);
            }
            (a, off)
        };
        let was = at_top(held.0, held.1);
        let dy = match by {
            Wheel::Px(px) => px,
            Wheel::Rows(n) => n * est,
            Wheel::SidePx(_) | Wheel::SideCols(_) => return false,
        };
        let (mut a, mut off) = at_top(was.0, was.1 - dy);
        // no room is left below the last row: a list as tall as its rows does not move at all
        let (mut i, mut y) = (a, off);
        while i < len && y < room {
            y += h(i);
            i += 1;
        }
        if y < room {
            (a, off) = at_top(a, off + room - y);
        }
        let Some(key) = list.key_now(e, a) else {
            return false;
        };
        // (the sums are of floats: a hundredth of a pixel is no move)
        if a == was.0 && (off - was.1).abs() < 0.01 {
            return false;
        }
        self.scroll_to(
            b,
            Anchor {
                key,
                offset: Lp(off),
            },
        );
        true
    }
}
