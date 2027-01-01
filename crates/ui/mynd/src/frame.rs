//! The frame: what a window's documents draw. It syncs the structure (`when`, `switch`, `each`, `list`), lays the
//! blocks out (again, within the frame, while a list moves its window), places them and emits their display items, and
//! gives the window's layer commits (`crate::layers`): the `Content` layer and one `Floating` layer per overlay card,
//! each with its scene when an item of it changed, and the exact damage. The host runs the engine's own frame
//! (`tafl::Engine::frame`) before it.

use std::collections::{HashMap, HashSet};

use glitnir::geom::Rect;
use glitnir::layer::LayerCommit;
use kvardi::{Lp, Scale};
use tafl::{Engine, Key, Origin};

use crate::view::ViewIn;

use crate::block::{BlockId, InstanceId, Kind};
use crate::host::Documents;
use crate::input::Wanted;
use crate::items::Emit;
use crate::layout::pass::{MAX_PASSES, Pass, Root};
use crate::layout::{Anchor, Hit, Placed};

/// What a frame needs: the engine, the window's scale, the fonts, the one shaped-line cache, the atlases the glyphs
/// go into, and the theme.
pub struct WindowFrame<'a> {
    pub engine: &'a mut Engine,
    pub window: u64,
    pub scale: Scale,
    pub fonts: &'a stafr::Fonts,
    pub cache: &'a mut stafr::LineCache,
    pub atlases: &'a mut glitnir::atlas::Atlases,
    pub theme: &'a mot::Theme,
}

/// One placed block as [`Documents::boxes`] gives it.
#[derive(Clone, Debug, PartialEq)]
pub struct BoxFact {
    pub id: BlockId,
    pub parent: Option<BlockId>,
    /// The block's kind: `text`, `icon`, `row`, `column`, `branch`, `show`, ...
    pub kind: &'static str,
    /// A text block's words, an icon's name; empty for a track.
    pub text: String,
    /// Where it was placed, logical px of its window.
    pub rect: crate::layout::LpRect,
}

/// The frame's counters since the documents were made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// Block layouts run.
    pub layouts: u64,
    /// Texts measured (a miss of the shaped-line cache: a new text, role or scale).
    pub measures: u64,
    /// Frames that drew.
    pub frames: u64,
}

impl Documents {
    /// The frame of window W.window for the instances ROOTS: the `Content` layer and one `Floating` layer per overlay
    /// card, each with its scene when an item of it changed (else `None`: the last one stands) and its damage (empty
    /// when nothing changed).
    pub fn frame(
        &mut self,
        b2: &saman::Blocking,
        w: WindowFrame,
        roots: &[InstanceId],
    ) -> villa::Result<Vec<LayerCommit>> {
        let WindowFrame {
            engine: e,
            window,
            scale,
            fonts,
            cache,
            atlases,
            theme,
        } = w;
        // the store's edits since the last frame (an extension's, from its own thread): their views get the version
        self.follow(e);
        let misses = cache.misses();
        let bits = scale.effective().to_bits();
        if self.lay.scale != Some(bits) {
            // every length in device px changed: nothing laid out before holds
            self.lay.cache.clear();
            self.lay.scale = Some(bits);
        }
        let mine: Vec<Root> = roots
            .iter()
            .filter_map(|i| self.instance(*i))
            .filter(|x| x.at.window == window)
            .map(|x| Root {
                block: x.root,
                rect: x.at.rect,
            })
            .collect();
        self.settle_controls(e, window, roots);
        for pass in 0..MAX_PASSES {
            self.sync(e);
            self.place_built_lists(window);
            self.start_lists(e, window);
            let mut p = Pass::new(
                &self.tree,
                &mut self.lay,
                e,
                (fonts, cache),
                &scale,
                &mut self.text,
            );
            p.run(b2, &mine);
            let windows = std::mem::take(&mut p.windows);
            let rooms = std::mem::take(&mut p.rooms);
            let rests = std::mem::take(&mut p.rests);
            let settled = windows.is_empty() && rooms.is_empty() && rests.is_empty();
            if settled || pass + 1 == MAX_PASSES {
                break;
            }
            for (b, now) in rooms {
                self.set_room(e, b, now);
            }
            for (b, now) in rests {
                self.set_rest(e, b, now);
            }
            for (b, first, count) in windows {
                self.set_window(e, b, first, count);
            }
        }
        // the placed children's positions, the canvases' shapes, and each view's focus, blink and decorations (a
        // formula whose reads did not change is not run)
        // a window with no focus, or with a given one, has it where the topmost document's first `autofocus` block puts it
        // (a given one stays while an `autofocus` block still puts it there). A chosen focus whose block is gone keeps its
        // entry: it is nowhere until a click or a key moves it
        let over = self
            .key_overlay(window)
            .and_then(|i| self.instance(i))
            .map(|x| x.root);
        let under = |r: BlockId| over.is_none_or(|top| r == top);
        // what a command sent the keys to ([`Documents::focus_view`]), once its block is there. Under an overlay the wish
        // waits, unless its block is in the overlay
        if let Some(wanted) = self.inp.wanted.get(&window) {
            let is = |b: BlockId| {
                let Some(n) = self.tree.get(b) else {
                    return false;
                };
                match wanted {
                    Wanted::View(view) => view.get().is_some_and(|view| {
                        matches!(&n.kind, Kind::View(v)
                            if matches!(v.src, crate::view::Source::View(o) if o.key() == view.key()))
                    }),
                    Wanted::Field(group) => {
                        matches!(n.kind, Kind::Input { .. })
                            && n.mods.group.as_deref() == Some(group.as_str())
                    }
                    Wanted::List(group) => {
                        matches!(n.kind, Kind::Each { windowed: true, .. })
                            && n.mods.group.as_deref() == Some(group.as_str())
                    }
                }
            };
            let built = mine
                .iter()
                .filter(|r| under(r.block))
                .flat_map(|r| self.tree.subtree(r.block))
                .find(|b| is(*b) && self.focusable(*b) && self.is_reached(window, *b));
            if let Some(b) = built {
                self.choose_block(window, b);
            }
        }
        let held = self.inp.focus.get(&window).copied();
        let follows = held.is_none_or(|f| f.given);
        if follows
            && (over.is_some() || !self.inp.wanted.contains_key(&window))
            && !held.is_some_and(|f| self.asks_for(f.block))
            && let Some(block) = self.asking(
                mine.iter()
                    .rev()
                    .filter(|r| under(r.block))
                    .flat_map(|r| self.tree.subtree(r.block)),
            )
        {
            let given = true;
            self.inp
                .focus
                .insert(window, crate::input::Focus { block, given });
        }
        match self.inp.focus.get(&window) {
            Some(f) if f.given => self.inp.drawn.insert(window, f.block),
            _ => self.inp.drawn.remove(&window),
        };
        let focus = self.focused(window);
        // the selected row of each list: its block, and whether the list has the focus (the list itself, or a field of its
        // group: the palette's field keeps the focus while Up and Down move the list's selection)
        let focus_group = focus
            .and_then(|f| self.tree.get(f))
            .and_then(|n| n.mods.group.clone());
        let mut selected: HashMap<BlockId, bool> = HashMap::new();
        for r in &mine {
            for b in self.tree.subtree(r.block) {
                let Some(Kind::Each {
                    windowed: true,
                    items,
                    list,
                    ..
                }) = self.tree.get(b).map(|n| &n.kind)
                else {
                    continue;
                };
                let group = self.tree.get(b).and_then(|n| n.mods.group.clone());
                // a list that is only read has no selected row
                if self.tree.get(b).is_some_and(|n| n.mods.reader) {
                    continue;
                }
                let has = focus == Some(b) || (group.is_some() && group == focus_group);
                // a list that has the focus and no selection shows its first row as the selected one: Enter runs that row
                // ([`Documents::activate`])
                let Some(k) = self
                    .selection(e, b)
                    .or_else(|| if has { list.key_now(e, 0) } else { None })
                else {
                    continue;
                };
                if let Some((_, item)) = items.iter().find(|(key, _)| *key == k) {
                    selected.insert(self.row_of_item(*item), has);
                }
            }
        }
        let words = self.words_to_draw(e, window);
        let mut views: HashMap<BlockId, ViewIn> = HashMap::new();
        for r in &mine {
            for b in self.tree.subtree(r.block) {
                match self.tree.get(b).map(|n| &n.kind) {
                    Some(Kind::Place { at }) => {
                        self.lay.places.insert(b, e.pull(*at));
                    }
                    Some(Kind::Canvas { draw, .. }) => {
                        self.lay.shapes.insert(b, e.pull(*draw));
                    }
                    Some(Kind::Picture(v)) => {
                        self.lay.pictured.insert(b, v.pull(e));
                    }
                    Some(Kind::View(v)) => {
                        let focused = focus == Some(b);
                        if e.peek(v.focus) != focused {
                            let f = v.focus;
                            e.write(Origin::Model, |w| f.set(w, focused));
                        }
                        let decos = v.decos.iter().map(|(k, f)| (*k, e.pull(*f))).collect();
                        views.insert(
                            b,
                            ViewIn {
                                focused,
                                blink: v.steady
                                    || (v.file && !self.shared.rules.cursor_blinks)
                                    || e.pull(v.blink),
                                decos,
                            },
                        );
                    }
                    _ => {}
                }
            }
        }
        // the places and the items, from each root. Only this window's instances are placed anew: the places of another
        // window's blocks stand, also when ROOTS names its instances
        let insts: HashSet<InstanceId> = mine
            .iter()
            .filter_map(|r| self.tree.get(r.block).map(|n| n.key.instance))
            .collect();
        let tree = &self.tree;
        self.lay.placed.retain(|b, _| {
            tree.get(*b)
                .is_some_and(|n| !insts.contains(&n.key.instance))
        });
        let mut emit = Emit {
            tree: &self.tree,
            lay: &mut self.lay,
            fonts,
            cache,
            atlases: &mut *atlases,
            theme,
            scale: &scale,
            out: Vec::new(),
            drawn: Vec::new(),
            floats: Vec::new(),
            stands: Vec::new(),
            into: None,
            card: None,
            rules: self.shared.rules,
            window: mine
                .iter()
                .map(|r| r.rect.to_px(&scale))
                .reduce(|a, b| a.bounds(&b))
                .unwrap_or_default(),
            text: &mut self.text,
            views: &views,
            drag: self.inp.drag.as_ref().and_then(|d| d.shape),
            linked: &self.inp.linked,
            preedit: &self.inp.preedit,
            edits: &self.inp.edits,
            focus,
            caret: None,
            selected: &selected,
            words: &words,
            hover: self.inp.hover.get(&window).copied(),
            menu_on: self.inp.menu_on.get(&window).copied(),
            dim: false,
            stale: false,
        };
        let mut full = Rect::default();
        for r in &mine {
            let px = r.rect.to_px(&scale);
            full = if full.is_empty() {
                px
            } else {
                full.bounds(&px)
            };
            emit.place(b2, r.block, r.rect.x.0, r.rect.y.0, px)?;
        }
        let drawn = std::mem::take(&mut emit.drawn);
        let (base, floats, stands, caret) = (emit.out, emit.floats, emit.stands, emit.caret);
        self.lay.drawn.insert(window, drawn);
        if self.lay.drawn.values().all(Vec::is_empty) {
            atlases.bgra.release_pictures();
        }
        match caret {
            Some(c) => self.lay.carets.insert(window, c),
            None => self.lay.carets.remove(&window),
        };
        let commits = self.lay.layers.commits(window, base, floats, stands, full);
        if commits.iter().any(|c| !c.damage.is_empty()) {
            self.lay.counters.frames += 1;
        }
        self.lay.counters.measures += cache.misses() - misses;
        self.prune();
        Ok(commits)
    }

    /// The pictures that the last frames of WINDOWS drew; what a window that is not among them drew is forgotten.
    pub fn pictures_drawn(&mut self, windows: &[u64]) -> Vec<crate::picture::Drawn> {
        self.lay.drawn.retain(|w, _| windows.contains(w));
        self.lay.drawn.values().flatten().copied().collect()
    }

    /// Window WINDOW's next frame is drawn whole: what its layers drew last is forgotten (a frame that was never shown).
    pub fn repaint(&mut self, window: u64) {
        self.lay.layers.forget(window);
    }

    /// Forget what the layout kept of blocks that are gone.
    fn prune(&mut self) {
        let tree = &self.tree;
        let live = |b: &BlockId| tree.get(*b).is_some();
        self.lay.cache.retain(|b, _| live(b));
        self.lay.runs.retain(|b, _| live(b));
        self.lay.pictured.retain(|b, _| live(b));
        self.lay.heights.retain(|b, _| live(b));
        self.lay.anchors.retain(|b, _| live(b));
        self.lay.tops.retain(|b, _| live(b));
        self.lay.bars.retain(|b, _| live(b));
        self.lay.words.retain(|b, _| live(b));
        self.lay.loose.retain(live);
        self.lay.shows.retain(|b, _| live(b));
        self.lay.placed.retain(|b, _| live(b));
        self.lay.splits.retain(|b, _| live(b));
        self.lay.places.retain(|b, _| live(b));
        self.lay.shapes.retain(|b, _| live(b));
        self.text.drawn.retain(|b, _| live(b));
    }

    /// Where block B was placed in the last frame; `None` when it was not (hidden by its track's drop order, out of
    /// its list's window, or gone).
    pub fn placed(&self, b: BlockId) -> Option<Placed> {
        self.lay.placed.get(&b).copied()
    }

    /// What the document said block B is to its host ([`crate::BlockRef::tag`]).
    pub fn tag(&self, b: BlockId) -> Option<&str> {
        self.tree.get(b)?.mods.tag.as_deref()
    }

    /// Whether block B carries TAG ([`Documents::tag`]), or is in a block that does.
    pub fn is_in(&self, b: BlockId, tag: &str) -> bool {
        let mut at = Some(b);
        while let Some(b) = at {
            if self.tag(b) == Some(tag) {
                return true;
            }
            at = self.tree.get(b).and_then(|n| n.parent);
        }
        false
    }

    /// The blocks of window WINDOW that carry TAG ([`Documents::tag`]), in document order.
    pub fn tagged(&self, window: u64, tag: &str) -> Vec<BlockId> {
        let roots = self.instances.iter().flatten();
        let roots = roots.filter(|x| x.at.window == window);
        roots
            .flat_map(|x| self.tree.subtree(x.root))
            .filter(|b| self.tag(*b) == Some(tag))
            .collect()
    }

    /// Every block under ROOT that the last frame placed, in document order, with its parent and its text: for a test of
    /// the geometry and for a scene's facts.
    pub fn boxes(&self, root: BlockId) -> Vec<BoxFact> {
        self.tree
            .subtree(root)
            .into_iter()
            .filter_map(|b| {
                let rect = self.lay.placed.get(&b)?.rect;
                let n = self.tree.get(b)?;
                Some(BoxFact {
                    id: b,
                    parent: n.parent,
                    kind: n.kind.name(),
                    text: self
                        .lay
                        .cache
                        .get(&b)
                        .and_then(|e| e.content.as_deref())
                        .unwrap_or_default()
                        .to_owned(),
                    rect,
                })
            })
            .collect()
    }

    /// What window WINDOW's point AT hits in the last frame's layout: from the last instance opened down, the last
    /// child that holds the point at each level (a child drawn later lies over an earlier one).
    pub fn hit(&self, window: u64, at: (Lp, Lp)) -> Option<Hit> {
        let holds = |b: BlockId| self.placed(b).is_some_and(|p| p.rect.contains(at));
        // an open list lies over the page: it is asked first
        if let Some(popup) = self.popup_of(window)
            && holds(popup)
        {
            let mut cur = popup;
            while let Some(k) = self
                .tree
                .children(cur)
                .into_iter()
                .rev()
                .find(|k| holds(*k))
            {
                cur = k;
            }
            return Some(self.hit_of(cur));
        }
        for (i, x) in self.instances.iter().enumerate().rev() {
            let Some(x) = x else {
                continue;
            };
            if !self.reaches(window, i) || x.at.window != window || !holds(x.root) {
                continue;
            }
            let mut blocks = vec![x.root];
            let mut cur = x.root;
            let takes = |k: BlockId| holds(k) && self.tree.get(k).is_some_and(|n| !n.mods.through);
            while let Some(k) = self
                .tree
                .children(cur)
                .into_iter()
                .rev()
                .find(|k| takes(*k))
            {
                blocks.push(k);
                cur = k;
            }
            blocks.reverse();
            let chain = blocks.iter().filter_map(|b| self.key_of(*b)).collect();
            let object = self.object(cur);
            return Some(Hit {
                chain,
                blocks,
                object,
                ty: object.map(|o| o.ty()),
            });
        }
        None
    }

    /// Scroll list block B so that A holds (the next frame places its rows from it).
    pub fn scroll_to(&mut self, b: BlockId, a: Anchor) {
        self.lay.shows.remove(&b);
        if self.tree.get(b).is_some_and(|n| n.mods.follow) {
            self.lay.loose.insert(b);
        }
        self.lay.anchors.insert(b, a);
    }

    /// List block B's anchor.
    pub fn anchor(&self, b: BlockId) -> Option<Anchor> {
        self.lay.anchors.get(&b).copied()
    }

    /// The block built for the item with key K of list or each block B, when it is built.
    pub fn item_block(&self, b: BlockId, k: Key) -> Option<BlockId> {
        match &self.tree.get(b)?.kind {
            Kind::Each { items, .. } => items.iter().find(|(x, _)| *x == k).map(|(_, id)| *id),
            _ => None,
        }
    }

    /// The row of a list's item ITEM: the block that says so ([`crate::Ui::item_row`]), else the whole item.
    pub(crate) fn row_of_item(&self, item: BlockId) -> BlockId {
        let marked = |b: &BlockId| {
            let n = self.tree.get(*b);
            n.is_some_and(|n| n.mods.item_row.is_some())
        };
        self.tree
            .subtree(item)
            .into_iter()
            .find(marked)
            .unwrap_or(item)
    }

    /// How many times block B was laid out.
    pub fn layouts_of(&self, b: BlockId) -> u64 {
        self.lay.runs.get(&b).copied().unwrap_or(0)
    }

    pub fn counters(&self) -> Counters {
        self.lay.counters
    }
}
