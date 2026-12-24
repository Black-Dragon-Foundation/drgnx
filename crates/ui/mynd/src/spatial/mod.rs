//! The spatial blocks (docs/develop/ui.md, "Spatial blocks"): a `split` whose sides scroll together through an
//! alignment's anchor pairs, a `stack` whose children sit at free positions (a `place`d child on a layer of its own, so
//! a move is a property change), and a `canvas` that draws shapes with a [`Pen`]; a shape may present an object.

pub mod graph;

use std::sync::Arc;

use glitnir::path::Path;
use kvardi::Lp;
use tafl::{AnyObj, List, Model, Obj, Rd, Stage, Wr};

use crate::block::{BlockId, Kind};
use crate::host::Documents;
use crate::ui::{BlockRef, Ui};

/// An item of a split's alignment: where it starts on the left side and on the right (logical px from each side's top).
/// Between two pairs the sides move in proportion; past the last, one for one.
pub trait Pair: Model {
    fn pair(it: Obj<Self>, r: &Rd) -> (Lp, Lp);
}

/// One shape a canvas drew.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Geom {
    Line((Lp, Lp), (Lp, Lp)),
    Rect((Lp, Lp), (Lp, Lp)),
    Circle((Lp, Lp), Lp),
    /// A filled path, its points in canvas logical px.
    Path(Arc<Path>),
    /// One line of text whose top-left is at the point.
    Text((Lp, Lp), Arc<str>),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ShapeSpec {
    pub geom: Geom,
    pub token: Option<mot::Token>,
    pub obj: Option<AnyObj>,
    /// The shape's name for an assistive technology (a presented shape is a node of its own).
    pub label: Option<String>,
}

/// The width of a minimap (logical px).
pub const MINIMAP_W: f32 = 80.0;
/// The height of one line's bar in a minimap (logical px).
pub const MINIMAP_ROW: f32 = 2.0;

/// What a canvas's draw function draws with: each call adds a shape, in canvas coordinates (logical px).
#[derive(Default)]
pub struct Pen {
    pub(crate) shapes: Vec<ShapeSpec>,
}

/// A shape just drawn: its style and the object it presents are set through this.
pub struct Shape<'p> {
    pen: &'p mut Pen,
    i: usize,
}

impl Pen {
    fn add(&mut self, geom: Geom) -> Shape<'_> {
        self.shapes.push(ShapeSpec {
            geom,
            token: None,
            obj: None,
            label: None,
        });
        let i = self.shapes.len() - 1;
        Shape { pen: self, i }
    }

    pub fn line(&mut self, a: (Lp, Lp), b: (Lp, Lp)) -> Shape<'_> {
        self.add(Geom::Line(a, b))
    }

    /// The rectangle at AT of SIZE.
    pub fn rect(&mut self, at: (Lp, Lp), size: (Lp, Lp)) -> Shape<'_> {
        self.add(Geom::Rect(at, size))
    }

    /// The circle at CENTRE of radius R.
    pub fn circle(&mut self, centre: (Lp, Lp), r: Lp) -> Shape<'_> {
        self.add(Geom::Circle(centre, r))
    }

    /// The filled path P, its points in canvas logical px.
    pub fn path(&mut self, p: &Path) -> Shape<'_> {
        self.add(Geom::Path(Arc::new(p.clone())))
    }

    /// TEXT, one line, its top-left at AT.
    pub fn text(&mut self, at: (Lp, Lp), text: &str) -> Shape<'_> {
        self.add(Geom::Text(at, Arc::from(text)))
    }
}

impl Shape<'_> {
    /// The shape's colour, a theme token.
    pub fn style(self, t: mot::Token) -> Self {
        if let Some(s) = self.pen.shapes.get_mut(self.i) {
            s.token = Some(t);
        }
        self
    }

    /// The shape presents IT: it gets IT's clicks, menu, drags and an assistive technology's node.
    pub fn present<T: Model>(self, it: Obj<T>) -> Self {
        self.present_any(it.erase())
    }

    /// The shape presents O, whose type is known by name only (Luau's).
    pub(crate) fn present_any(self, o: AnyObj) -> Self {
        if let Some(s) = self.pen.shapes.get_mut(self.i) {
            s.obj = Some(o);
        }
        self
    }

    /// The shape's name for an assistive technology (a presented shape's node; its type's name without one).
    pub fn label(self, l: &str) -> Self {
        if let Some(s) = self.pen.shapes.get_mut(self.i) {
            s.label = Some(l.to_string());
        }
        self
    }
}

impl Geom {
    /// Whether the shape holds point (X, Y) (canvas logical px); a line holds what lies within 3 px of it.
    fn holds(&self, x: f32, y: f32) -> bool {
        match *self {
            Geom::Rect((l, t), (w, h)) => x >= l.0 && y >= t.0 && x < l.0 + w.0 && y < t.0 + h.0,
            Geom::Circle((cx, cy), r) => (x - cx.0).hypot(y - cy.0) <= r.0,
            Geom::Path(_) | Geom::Text(..) => false,
            Geom::Line((ax, ay), (bx, by)) => {
                let (dx, dy) = (bx.0 - ax.0, by.0 - ay.0);
                let len2 = dx * dx + dy * dy;
                let t = if len2 == 0.0 {
                    0.0
                } else {
                    (((x - ax.0) * dx + (y - ay.0) * dy) / len2).clamp(0.0, 1.0)
                };
                (x - (ax.0 + t * dx)).hypot(y - (ay.0 + t * dy)) <= LINE_REACH
            }
        }
    }
}

/// How far from a line a point still hits it (logical px).
const LINE_REACH: f32 = 3.0;

/// The other side's offset when side FROM is at TO, through PAIRS (each `(left, right)`, in order): in proportion
/// between two pairs, one for one before the first and past the last.
fn follow(pairs: &[(f32, f32)], from: usize, to: f32) -> f32 {
    let side = |p: &(f32, f32)| if from == 0 { (p.0, p.1) } else { (p.1, p.0) };
    let mut last = (0.0f32, 0.0f32);
    for (i, p) in pairs.iter().map(side).enumerate() {
        if to < p.0 {
            if i == 0 {
                return to - p.0 + p.1;
            }
            let span = p.0 - last.0;
            let t = if span > 0.0 {
                (to - last.0) / span
            } else {
                1.0
            };
            return last.1 + t * (p.1 - last.1);
        }
        last = p;
    }
    to - last.0 + last.1
}

impl Ui<'_> {
    /// Two sides (F builds them, the first two blocks) that scroll together through ALIGN's anchor pairs.
    pub fn split<A: Pair>(&mut self, align: List<A>, f: impl FnOnce(&mut Ui)) -> BlockRef<'_> {
        let pairs = self
            .e
            .formula(self.slab, Stage::Formula, move |r| pairs_of(align, r));
        self.track(Kind::Split { pairs }, f)
    }

    /// A split over ALIGN, whose item type is known by name only (Luau's), its pairs read through PAIR.
    pub(crate) fn split_any(
        &mut self,
        align: tafl::AnyList,
        pair: crate::lua::types::PairFn,
        f: impl FnOnce(&mut Ui),
    ) -> BlockRef<'_> {
        let pairs = self.e.formula(self.slab, Stage::Formula, move |r| {
            align
                .window(r, 0..align.len(r))
                .into_iter()
                .filter_map(|o| pair(o, r))
                .collect()
        });
        self.track(Kind::Split { pairs }, f)
    }

    /// Children at free positions, in z order: a [`Ui::place`]d child sits where its position says.
    pub fn stack(&mut self, f: impl FnOnce(&mut Ui)) -> BlockRef<'_> {
        self.track(Kind::Stack, f)
    }

    /// F's blocks at the position AT computes, inside a stack, on a layer of their own: a move changes the layer's
    /// position, never its pixels.
    pub fn place(
        &mut self,
        at: impl Fn(&Rd) -> (Lp, Lp) + 'static,
        f: impl FnOnce(&mut Ui),
    ) -> BlockRef<'_> {
        let at = self.e.formula(self.slab, Stage::Formula, move |r| {
            let (x, y) = at(r);
            (x.0, y.0)
        });
        self.track(Kind::Place { at }, f)
    }

    /// A canvas that DRAW draws; LABEL is its name for an assistive technology (required). DRAW runs again only when
    /// what it read changed.
    pub fn canvas(&mut self, label: &str, draw: impl Fn(&Rd, &mut Pen) + 'static) -> BlockRef<'_> {
        let draw = self.e.formula(self.slab, Stage::Formula, move |r| {
            let mut pen = Pen::default();
            draw(r, &mut pen);
            pen.shapes
        });
        self.track(
            Kind::Canvas {
                label: label.to_string(),
                draw,
            },
            |_| {},
        )
    }

    /// View V's lines as bars, with its viewport, at the right edge of the stack it is in, on a layer of its own.
    pub fn minimap(&mut self, v: Obj<crate::view::ViewModel>) -> BlockRef<'_> {
        self.track(Kind::Minimap { view: v }, |_| {})
    }
}

/// What a type's `move` command runs: the object and the offset it was dragged by (logical px).
pub(crate) type MoveFn = std::rc::Rc<dyn Fn(&mut Wr, AnyObj, (Lp, Lp)) -> villa::Result<()>>;

impl Documents {
    /// T's `move` command ID: a T dragged inside a canvas and dropped on no target moves by the drag's offset.
    pub fn move_command<T: Model>(
        &mut self,
        id: &str,
        f: impl Fn(&mut Wr, Obj<T>, (Lp, Lp)) -> villa::Result<()> + 'static,
    ) {
        let name = id.to_string();
        let run: MoveFn = std::rc::Rc::new(move |w, o, by| {
            let it = o.downcast::<T>().ok_or_else(|| {
                villa::Error::invalid(format!("The command `{name}` moves a {}.", T::TYPE))
            })?;
            f(w, it, by)
        });
        self.cmds
            .moves
            .insert(T::TYPE, (bod::CommandId::from(id), run));
    }

    /// Run the `move` of the shape dragged by D (when its type has one), by its offset.
    pub(crate) fn move_shape(&mut self, e: &mut tafl::Engine, d: &crate::drag::Drag) {
        let (Some(s), Some((id, run))) = (d.shape, self.cmds.moves.get(d.ty).cloned()) else {
            return;
        };
        let by = (Lp(s.to.0.0 - s.from.0.0), Lp(s.to.1.0 - s.from.1.0));
        if let Err(err) = e.write(tafl::Origin::User, |w| run(w, d.obj, by)) {
            tracing::warn!("the command `{id}` failed: {err}");
        }
    }

    /// The shape of canvas B under AT (window logical px) that presents an object: its index and its object.
    pub(crate) fn shape_index_at(&self, b: BlockId, at: (Lp, Lp)) -> Option<(usize, AnyObj)> {
        let p = self.placed(b)?;
        let shapes = self.lay.shapes.get(&b)?;
        let (x, y) = (at.0.0 - p.rect.x.0, at.1.0 - p.rect.y.0);
        shapes
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, s)| s.geom.holds(x, y))
            .find_map(|(i, s)| Some((i, s.obj?)))
    }

    /// T's alignment pairs are readable by name: Luau's `ui.split` over a collection of T. T is exposed too.
    pub fn expose_pairs<T: Pair + Send + Sync>(&mut self) {
        self.types.borrow_mut().expose_pairs::<T>();
    }

    /// T's ranges are readable by name: Luau's decorations of T. T is exposed too.
    pub fn expose_ranged<T: crate::view::Ranged + Send + Sync>(&mut self) {
        self.types.borrow_mut().expose_ranged::<T>();
    }
}

/// ALIGN's pairs in order.
fn pairs_of<A: Pair>(align: List<A>, r: &Rd) -> Vec<(f32, f32)> {
    align
        .window(r, 0..align.len(r))
        .iter()
        .map(|it| {
            let (a, b) = A::pair(it, r);
            (a.0, b.0)
        })
        .collect()
}

impl Documents {
    /// Scroll side SIDE (0 or 1) of split block B to TO; the other side follows through the alignment.
    pub fn scroll_split(&mut self, e: &mut tafl::Engine, b: BlockId, side: usize, to: Lp) {
        let Some(Kind::Split { pairs }) = self.tree.get(b).map(|n| &n.kind) else {
            return;
        };
        let pairs = e.pull(*pairs);
        let other = Lp(follow(&pairs, side.min(1), to.0));
        let s = if side == 0 { (to, other) } else { (other, to) };
        self.lay.splits.insert(b, s);
    }

    /// Split block B's two scroll offsets.
    pub fn split_scroll(&self, b: BlockId) -> Option<(Lp, Lp)> {
        match self.tree.get(b).map(|n| &n.kind) {
            Some(Kind::Split { .. }) => Some(
                self.lay
                    .splits
                    .get(&b)
                    .copied()
                    .unwrap_or((Lp(0.0), Lp(0.0))),
            ),
            _ => None,
        }
    }

    /// The object of the topmost shape of canvas B under AT (window logical px) that presents one.
    pub(crate) fn shape_at(&self, b: BlockId, at: (Lp, Lp)) -> Option<AnyObj> {
        self.shape_index_at(b, at).map(|(_, o)| o)
    }
}
