//! Typed commands: a command whose parameters are model objects. One taking `Obj<T>` is on T's menu candidates; one
//! taking `(Obj<T>, Obj<U>)` is a drop target of a T dragged onto a U (Task 6). A command runs in a write transaction
//! of its own, with its origin. The table names each by its `bod` id; its entry in `bod::Registry` (the palette, keys,
//! agents) comes with the agent API (Task 17).

use std::collections::BTreeMap;
use std::rc::Rc;

use bod::CommandId;
use tafl::{AnyObj, Model, Obj, Wr};

type Run = Rc<dyn Fn(&mut Wr, &[AnyObj]) -> villa::Result<()>>;

/// One typed command: its parameters' type names, in order, and its code.
#[derive(Clone)]
pub(crate) struct Typed {
    pub params: Vec<&'static str>,
    pub run: Run,
}

/// The typed commands by id, and each type's `move` (a canvas shape dragged and dropped on no target).
#[derive(Default)]
pub(crate) struct Table {
    pub by_id: BTreeMap<CommandId, Typed>,
    pub moves: std::collections::HashMap<&'static str, (CommandId, crate::spatial::MoveFn)>,
}

fn arg<T: Model>(args: &[AnyObj], i: usize, id: &str) -> villa::Result<Obj<T>> {
    args.get(i).and_then(|a| a.downcast::<T>()).ok_or_else(|| {
        villa::Error::invalid(format!("The command `{id}` takes a {} here.", T::TYPE))
    })
}

impl Table {
    pub fn one<T: Model>(
        &mut self,
        id: &str,
        f: impl Fn(&mut Wr, Obj<T>) -> villa::Result<()> + 'static,
    ) {
        let name = id.to_string();
        self.by_id.insert(
            CommandId::from(id),
            Typed {
                params: vec![T::TYPE],
                run: Rc::new(move |w, args| f(w, arg::<T>(args, 0, &name)?)),
            },
        );
    }

    pub fn two<T: Model, U: Model>(
        &mut self,
        id: &str,
        f: impl Fn(&mut Wr, Obj<T>, Obj<U>) -> villa::Result<()> + 'static,
    ) {
        let name = id.to_string();
        self.by_id.insert(
            CommandId::from(id),
            Typed {
                params: vec![T::TYPE, U::TYPE],
                run: Rc::new(move |w, args| {
                    f(w, arg::<T>(args, 0, &name)?, arg::<U>(args, 1, &name)?)
                }),
            },
        );
    }

    /// The commands that take (T, U): what a T dropped on a U may run.
    pub fn drops(&self, t: &str, u: &str) -> Vec<CommandId> {
        self.by_id
            .iter()
            .filter(|(_, c)| c.params.len() == 2 && c.params[0] == t && c.params[1] == u)
            .map(|(id, _)| id.clone())
            .collect()
    }
}
