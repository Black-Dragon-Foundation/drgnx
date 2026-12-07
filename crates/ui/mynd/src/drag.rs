//! Typed drag and drop: a drag carries its object's type and reference, with text and `text/uri-list` fallbacks for
//! other apps. Every visible presentation of a type U with a command taking (T, U) is a target and is lit. A drop with
//! one command runs it; with several it opens a menu of them.

use bod::CommandId;
use kvardi::Lp;
use tafl::{AnyObj, Engine, Origin};

use crate::block::{BlockId, Kind};
use crate::host::Documents;
use crate::menu::Menu;

/// A drag in progress.
#[derive(Clone, PartialEq, Debug)]
pub struct Drag {
    pub ty: &'static str,
    pub obj: AnyObj,
    pub text: String,
    pub uris: Vec<String>,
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

    /// Start dragging the object block B shows; the targets light. False when B shows none.
    pub(crate) fn start_drag(&mut self, e: &mut Engine, b: BlockId) -> bool {
        let Some(obj) = self.object(b) else {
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
        });
        true
    }

    /// Drop the drag at AT in window WINDOW: on a lit target, its one command runs, or a menu of its commands opens.
    pub(crate) fn drop_at(&mut self, e: &mut Engine, window: u64, at: (Lp, Lp)) {
        let lit = std::mem::take(&mut self.inp.lit);
        let Some(d) = self.inp.drag.take() else {
            return;
        };
        let Some(target) = self
            .hit(window, at)
            .and_then(|h| h.blocks.into_iter().find(|b| lit.contains(b)))
        else {
            return;
        };
        let Some(on) = self.object(target) else {
            return;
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
                self.inp.menu = Some(Menu {
                    commands: cmds,
                    args: vec![d.obj, on],
                });
            }
        }
    }
}
