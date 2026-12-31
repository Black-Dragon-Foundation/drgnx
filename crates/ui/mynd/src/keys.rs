//! Keys in context: the focus's terms for `lykill`'s `when` (`focus == File`, `doc == Palette`), and the list keys
//! that move the selection inside the event, with no frame in between. A list's selection is a key (it survives a
//! resync: the new items find it again); lists of one group share one.

use bod::CommandId;
use lykill::{KeyCode, KeyContext, KeyEvent, Named, Resolution};
use tafl::{Engine, Key, Origin};

use crate::block::{BlockId, Kind};
use crate::host::Documents;
use crate::input::Handled;
use crate::layout::{Anchor, Hit};

/// The key context of a focus: `focus` is the innermost presentation's type, `doc` the document's name.
pub fn context_terms(focus: &Hit, doc: &str) -> KeyContext {
    let cx = KeyContext::new().with("doc", doc);
    match focus.ty {
        Some(ty) => cx.with("focus", ty),
        None => cx,
    }
}

impl Documents {
    /// A key press in window WINDOW: Tab walks the focus; the focused list or field takes its keys; then the keymap
    /// resolves the key in the focus's context, and a typed command runs with the focus's object.
    pub fn key(
        &mut self,
        b2: &saman::Blocking,
        e: &mut Engine,
        window: u64,
        ev: KeyEvent,
    ) -> Handled {
        let plain = !ev.ctrl && !ev.alt && !ev.sup;
        if plain && ev.key == KeyCode::Named(Named::Tab) {
            return if self.walk_focus(window, ev.shift) {
                Handled::Yes
            } else {
                Handled::No
            };
        }
        // Enter or a typed character is for the block that has the focus: the focus stays with it
        if plain {
            self.choose(window);
        }
        let focus = self.focused(window);
        if plain
            && let Some(b) = focus
            && self.control_key(e, window, b, ev.key)
        {
            return Handled::Yes;
        }
        // Backspace in a list that gives its letters takes the last one off, and goes on in the field
        if plain
            && ev.key == KeyCode::Named(Named::Backspace)
            && let Some(field) = focus.and_then(|b| self.field_of_list(b))
            && self
                .focused_field(e, window)
                .is_some_and(|(_, text)| !text.is_empty())
        {
            self.choose_block(window, field);
            self.field_key(b2, e, field, Named::Backspace);
            return Handled::Yes;
        }
        if let (Some(b), true, KeyCode::Named(k)) = (focus, plain, ev.key) {
            // the cursor of a field is at its end: a key that moves it ends the selection
            if matches!(k, Named::Left | Named::Right | Named::Home | Named::End) {
                self.field_unselect(b);
            }
            if self.list_key(e, b, k) || self.field_key(b2, e, b, k) {
                return Handled::Yes;
            }
            // an arrow from a row that Tab stands on moves the list's one selection, and the list takes the focus
            if matches!(k, Named::Up | Named::Down | Named::PageUp | Named::PageDown)
                && let Some((list, key)) = self.row_of_block(b)
            {
                self.select(list, key);
                if self.list_key(e, list, k) {
                    self.set_focus(window, list);
                    return Handled::Yes;
                }
            }
            // a field in the group of a list drives that list: the focus stays in the field (the palette's)
            if let Some(list) = self.group_list(b) {
                if matches!(k, Named::Up | Named::Down | Named::PageUp | Named::PageDown)
                    && self.list_key(e, list, k)
                {
                    return Handled::Yes;
                }
                if k == Named::Enter && self.activate(e, list) {
                    return Handled::Yes;
                }
            }
            // Enter on a list runs the selected row's default command
            if k == Named::Enter && self.activate(e, b) {
                return Handled::Yes;
            }
        }
        let cx = match focus {
            Some(b) => {
                let doc = self.doc_name(b);
                context_terms(&self.hit_of(b), &doc)
            }
            None => KeyContext::new(),
        };
        let Resolution::Command(id) = self.inp.keymap.resolve(&[ev], &cx) else {
            return Handled::No;
        };
        let id = CommandId::from(id.as_str());
        let Some(c) = self.cmds.by_id.get(&id) else {
            return Handled::No;
        };
        let obj = focus.and_then(|b| self.object(b));
        let args: Vec<tafl::AnyObj> = match obj {
            Some(o) if c.params.first() == Some(&o.ty()) => vec![o],
            _ => Vec::new(),
        };
        if let Err(err) = self.run(e, &id, &args, Origin::User) {
            tracing::warn!("the command `{id}` failed: {err}");
        }
        Handled::Yes
    }

    /// B as a hit: B and the blocks above it, innermost first, and the object it shows.
    pub(crate) fn hit_of(&self, b: BlockId) -> Hit {
        let mut blocks = Vec::new();
        let mut at = Some(b);
        while let Some(x) = at {
            let Some(n) = self.tree.get(x) else { break };
            blocks.push(x);
            at = n.parent;
        }
        let object = self.object(b);
        Hit {
            chain: blocks.iter().filter_map(|x| self.key_of(*x)).collect(),
            blocks,
            object,
            ty: object.map(|o| o.ty()),
        }
    }

    /// The name of the document B belongs to.
    fn doc_name(&self, b: BlockId) -> String {
        self.tree
            .get(b)
            .and_then(|n| self.instance(n.key.instance))
            .map(|x| x.name.to_string())
            .unwrap_or_default()
    }

    /// The list in the group of block B (a field, say), in B's own document: the list that B's keys drive.
    pub(crate) fn group_list(&self, b: BlockId) -> Option<BlockId> {
        let n = self.tree.get(b)?;
        let group = n.mods.group.as_ref()?;
        let root = self.instance(n.key.instance)?.root;
        self.tree.subtree(root).into_iter().find(|x| {
            *x != b
                && self.tree.get(*x).is_some_and(|m| {
                    matches!(m.kind, Kind::Each { windowed: true, .. })
                        && m.mods.group.as_ref() == Some(group)
                })
        })
    }

    /// Run the default command of list block L's selected row (the first row when none is selected) on the row's object;
    /// whether there was a row and a command.
    fn activate(&mut self, e: &mut Engine, l: BlockId) -> bool {
        let Some(Kind::Each { list, items, .. }) = self.tree.get(l).map(|n| &n.kind) else {
            return false;
        };
        let (list, items) = (*list, items.clone());
        // the text may have changed since the last frame: the row is one of the list as it is now
        list.pull(e);
        let Some(key) = self.selection(e, l).or_else(|| list.key_now(e, 0)) else {
            return false;
        };
        let built = items.iter().find(|(k, _)| *k == key).and_then(|(_, row)| {
            match self.tree.get(*row).map(|n| &n.kind) {
                Some(Kind::Item { obj, .. }) => Some(*obj),
                _ => None,
            }
        });
        // a selected row that is scrolled out of view is not built: the list still holds its item
        let Some(obj) = built.or_else(|| list.index_now(e, key).and_then(|i| list.obj_now(e, i)))
        else {
            return false;
        };
        let Some(id) = self.default_of(obj) else {
            return false;
        };
        if let Err(err) = self.run(e, &id, &[obj], Origin::User) {
            tracing::warn!("the command `{id}` failed: {err}");
        }
        true
    }

    /// A list key on list block B: down, up, home, end, page down and page up move the selection now; a row out of
    /// view becomes the list's anchor.
    fn list_key(&mut self, e: &mut Engine, b: BlockId, k: Named) -> bool {
        if self.tree.get(b).is_some_and(|n| n.mods.reader) {
            return self.read_key(e, b, k);
        }
        let Some(Kind::Each {
            list,
            windowed: true,
            view,
            ..
        }) = self.tree.get(b).map(|n| &n.kind)
        else {
            return false;
        };
        let (list, view) = (*list, *view);
        list.pull(e);
        let len = list.len_now(e);
        if len == 0 {
            return false;
        }
        let (_, count) = e.peek(view);
        let page = count.max(1);
        // with no selection the first row is drawn as the selected one: the keys move from it
        let cur = self
            .selection(e, b)
            .and_then(|k| list.index_now(e, k))
            .unwrap_or(0);
        let to = match k {
            Named::Down => (cur + 1).min(len - 1),
            Named::Up => cur.saturating_sub(1),
            Named::Home => 0,
            Named::End => len - 1,
            Named::PageDown => (cur + page).min(len - 1),
            Named::PageUp => cur.saturating_sub(page),
            _ => return false,
        };
        let Some(key) = list.key_now(e, to) else {
            return false;
        };
        self.select(b, key);
        self.reveal(e, b, to);
        true
    }

    /// Row I of list block B is one the user sees, whole: a row above the view comes to the top edge, a row below it
    /// to the bottom edge.
    pub(crate) fn reveal(&mut self, e: &mut Engine, b: BlockId, i: usize) {
        let Some(Kind::Each { list, .. }) = self.tree.get(b).map(|n| &n.kind) else {
            return;
        };
        let list = *list;
        let Some(key) = list.key_now(e, i) else {
            return;
        };
        self.lay.shows.remove(&b);
        let offset = match (self.placed(b), self.lay.heights.get(&b)) {
            (Some(placed), Some(heights)) => {
                let est = heights.estimate().0.max(1.0);
                let (a, off) = self.lay.held(e, b, list);
                let h = |i: usize| {
                    list.key_now(e, i)
                        .map_or(est, |k| heights.get(k).0)
                        .max(1.0)
                };
                let top = if i >= a {
                    off + (a..i).map(h).sum::<f32>()
                } else {
                    off - (i..a).map(h).sum::<f32>()
                };
                let room = placed.rect.h.0;
                if top < 0.0 {
                    0.0
                } else if top + h(i) > room {
                    (room - h(i)).max(0.0)
                } else {
                    return;
                }
            }
            // not laid out yet: the layout knows where the row is when it has the rows
            _ => {
                self.lay.shows.insert(b, key);
                return;
            }
        };
        self.scroll_to(
            b,
            Anchor {
                key,
                offset: kvardi::Lp(offset),
            },
        );
    }

    /// The name of B's selection: its group in its window, or the list itself.
    fn selection_name(&self, b: BlockId) -> String {
        let node = self.tree.get(b);
        let window = node
            .and_then(|n| self.instance(n.key.instance))
            .map_or(0, |x| x.at.window);
        node.and_then(|n| n.mods.group.as_deref()).map_or_else(
            || format!("list {}.{}", b.idx, b.round),
            |g| group_name(g, window),
        )
    }

    /// List block B's selected item (its group's, when it has one), while the item is in the list.
    pub fn selection(&self, e: &mut Engine, b: BlockId) -> Option<Key> {
        let Some(Kind::Each { list, .. }) = self.tree.get(b).map(|n| &n.kind) else {
            return None;
        };
        let k = *self.inp.selection.get(&self.selection_name(b))?;
        list.index_now(e, k).map(|_| k)
    }

    /// Select item I of the list that window WINDOW's focused field drives, when there is one.
    pub fn select_nth(&mut self, e: &mut Engine, window: u64, i: usize) {
        let Some(l) = self.focused(window).and_then(|f| self.group_list(f)) else {
            return;
        };
        let Some(Kind::Each { list, .. }) = self.tree.get(l).map(|n| &n.kind) else {
            return;
        };
        let list = *list;
        list.pull(e);
        if let Some(k) = list.key_now(e, i) {
            self.select(l, k);
            // a selected row is one the user sees
            self.reveal(e, l, i);
        }
    }

    /// Select the item with key K in list block B (and in every list of its group).
    pub fn select(&mut self, b: BlockId, k: Key) {
        let name = self.selection_name(b);
        self.inp.selection.insert(name, k);
    }
}

/// The name of the selection that the lists of group GROUP share in window WINDOW. Each window has its own.
pub(crate) fn group_name(group: &str, window: u64) -> String {
    format!("group {group}\0{window}")
}
