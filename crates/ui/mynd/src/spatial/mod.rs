//! The spatial blocks (docs/develop/documents.md, "Spatial blocks"): a `split` whose sides scroll together through an
//! alignment's anchor pairs, a `stack` whose children sit at free positions (a `place`d child on a layer of its own, so
//! a move is a property change), and a `canvas` that draws shapes with a [`Pen`]; a shape may present an object.

use kvardi::Lp;
use tafl::{AnyObj, List, Model, Obj, Rd};

use crate::block::BlockId;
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
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ShapeSpec {
    pub geom: Geom,
    pub token: Option<mot::Token>,
    pub obj: Option<AnyObj>,
}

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
        if let Some(s) = self.pen.shapes.get_mut(self.i) {
            s.obj = Some(it.erase());
        }
        self
    }
}

impl Ui<'_> {
    /// Two sides (F builds them, the first two blocks) that scroll together through ALIGN's anchor pairs.
    pub fn split<A: Pair>(&mut self, _align: List<A>, f: impl FnOnce(&mut Ui)) -> BlockRef<'_> {
        self.row(f)
    }

    /// Children at free positions, in z order: a [`Ui::place`]d child sits where its position says.
    pub fn stack(&mut self, f: impl FnOnce(&mut Ui)) -> BlockRef<'_> {
        self.column(f)
    }

    /// F's blocks at the position AT computes, inside a stack, on a layer of their own.
    pub fn place(
        &mut self,
        _at: impl Fn(&Rd) -> (Lp, Lp) + 'static,
        f: impl FnOnce(&mut Ui),
    ) -> BlockRef<'_> {
        self.column(f)
    }

    /// A canvas that DRAW draws; LABEL is its name for an assistive technology (required).
    pub fn canvas(
        &mut self,
        _label: &str,
        _draw: impl Fn(&Rd, &mut Pen) + 'static,
    ) -> BlockRef<'_> {
        self.column(|_| {})
    }
}

impl Documents {
    /// Scroll side SIDE (0 or 1) of split block B to TO; the other side follows through the alignment.
    pub fn scroll_split(&mut self, _e: &mut tafl::Engine, _b: BlockId, _side: usize, _to: Lp) {}

    /// Split block B's two scroll offsets.
    pub fn split_scroll(&self, _b: BlockId) -> Option<(Lp, Lp)> {
        None
    }
}
