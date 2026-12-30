//! Typed drag and drop: a drag carries its object's type and reference, with text and `text/uri-list` fallbacks for
//! other apps. Every visible presentation of a type U with a command taking (T, U) is a target and is lit. A drop with
//! one command runs it; with several the user chooses one ([`Handled::Offers`]).

use bod::CommandId;
use kvardi::Lp;
use tafl::{AnyObj, Engine, Origin};

use crate::block::{BlockId, Kind};
use crate::host::Documents;
use crate::input::{Handled, Offer};

/// A drag in progress.
#[derive(Clone, PartialEq, Debug)]
pub struct Drag {
    pub ty: &'static str,
    pub obj: AnyObj,
    pub text: String,
    pub uris: Vec<String>,
    /// A canvas shape's drag: the shape follows the pointer on a layer of its own.
    pub shape: Option<ShapeDrag>,
}

/// A canvas shape dragged: its canvas, its index there, where the drag started and where the pointer is (window
/// logical px).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct ShapeDrag {
    pub canvas: BlockId,
    pub index: usize,
    pub from: (Lp, Lp),
    pub to: (Lp, Lp),
}

impl Documents {
    /// The drag in progress.
    pub fn drag(&self) -> Option<&Drag> {
        self.inp.drag.as_ref()
    }

    /// The blocks lit as drop targets of the drag in progress, or of a command picking an argument.
    pub fn lit(&self) -> &[BlockId] {
        &self.inp.lit
    }

    /// The commands a T dropped on block B runs (those taking a T and B's object's type).
    pub fn drop_commands(&self, t: &str, b: BlockId) -> Vec<CommandId> {
        self.object(b)
            .map(|o| self.cmds.drops(t, o.ty()))
            .unwrap_or_default()
    }

    /// The presentations the last frame placed, in document order.
    pub(crate) fn visible_shows(&self) -> Vec<BlockId> {
        self.instances
            .iter()
            .flatten()
            .flat_map(|x| self.find(x.root, "show"))
            .filter(|b| self.lay.placed.contains_key(b))
            .collect()
    }

    /// Start dragging the object block B shows (on a canvas, the shape under AT, where the press was); the targets
    /// light. False when B shows none.
    pub(crate) fn start_drag(&mut self, e: &mut Engine, b: BlockId, at: (Lp, Lp)) -> bool {
        let shape = self.shape_index_at(b, at);
        let Some(obj) = shape.map(|(_, o)| o).or_else(|| self.object(b)) else {
            return false;
        };
        let source = self.hit_of(b).blocks.into_iter().find(|x| {
            matches!(
                self.tree.get(*x).map(|n| &n.kind),
                Some(Kind::Show { .. } | Kind::Item { .. })
            )
        });
        let text = source.map(|s| self.text(e, s)).unwrap_or_default();
        let ty = obj.ty();
        self.inp.lit = self
            .visible_shows()
            .into_iter()
            .filter(|s| Some(*s) != source && !self.drop_commands(ty, *s).is_empty())
            .collect();
        self.inp.drag = Some(Drag {
            ty,
            obj,
            text,
            uris: Vec::new(),
            shape: shape.map(|(index, _)| ShapeDrag {
                canvas: b,
                index,
                from: at,
                to: at,
            }),
        });
        true
    }

    /// The pointer of the drag in progress is at AT: a dragged shape follows it.
    pub(crate) fn drag_to(&mut self, at: (Lp, Lp)) {
        if let Some(s) = self.inp.drag.as_mut().and_then(|d| d.shape.as_mut()) {
            s.to = at;
        }
    }

    /// Drop the drag at AT in window WINDOW: on a lit target, its one command runs, or the answer has its commands to
    /// choose from; a canvas shape dropped on no target runs its type's `move` by the drag's offset.
    pub(crate) fn drop_at(&mut self, e: &mut Engine, window: u64, at: (Lp, Lp)) -> Handled {
        self.drag_to(at);
        let lit = std::mem::take(&mut self.inp.lit);
        let Some(d) = self.inp.drag.take() else {
            return Handled::Yes;
        };
        let Some(target) = self
            .hit(window, at)
            .and_then(|h| h.blocks.into_iter().find(|b| lit.contains(b)))
        else {
            self.move_shape(e, &d);
            return Handled::Yes;
        };
        let Some(on) = self.object(target) else {
            return Handled::Yes;
        };
        let cmds = self.drop_commands(d.ty, target);
        match cmds.as_slice() {
            [] => {}
            [id] => {
                if let Err(err) = self.run(e, id, &[d.obj, on], Origin::User) {
                    tracing::warn!("the command `{id}` failed: {err}");
                }
            }
            _ => {
                return Handled::Offers(Offer {
                    commands: cmds,
                    args: vec![d.obj, on],
                });
            }
        }
        Handled::Yes
    }
}
