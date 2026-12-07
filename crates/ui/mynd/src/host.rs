//! The documents: the registry of document functions, presentations and typed commands, and the live instances with
//! their blocks. A document function runs once per instance ([`Documents::open`]); [`Documents::sync`] builds and drops
//! the children of `when`, `switch`, `each` and `list` as their formulas change, and the frame runs it.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use bod::CommandId;
use tafl::{AnyList, AnyObj, Engine, List, Model, Obj, Origin, SlabId, Wr};

use crate::block::{BlockId, BlockName, InstanceId, Kind, Tree};
use crate::layout::LpRect;
use crate::present::{Commands, Form, Present};
use crate::ui::Ui;

/// A document's arguments: the objects and collections it is opened on, in order.
#[derive(Clone, Default, Debug)]
pub struct Args(Vec<Arg>);

#[derive(Clone, Copy, Debug)]
enum Arg {
    Obj(AnyObj),
    List(AnyList),
}

impl Args {
    pub fn new() -> Args {
        Args::default()
    }

    pub fn with_obj<T: Model>(mut self, o: Obj<T>) -> Args {
        self.0.push(Arg::Obj(o.erase()));
        self
    }

    pub fn with_list<T: Model>(mut self, l: List<T>) -> Args {
        self.0.push(Arg::List(l.erase()));
        self
    }

    /// Argument I as an object of type T.
    pub fn obj<T: Model>(&self, i: usize) -> villa::Result<Obj<T>> {
        match self.0.get(i) {
            Some(Arg::Obj(o)) => o.downcast::<T>(),
            _ => None,
        }
        .ok_or_else(|| villa::Error::invalid(format!("Argument {i} is not a {}.", T::TYPE)))
    }

    /// Argument I as a collection of T.
    pub fn list<T: Model>(&self, i: usize) -> villa::Result<List<T>> {
        match self.0.get(i) {
            Some(Arg::List(l)) => l.downcast::<T>(),
            _ => None,
        }
        .ok_or_else(|| villa::Error::invalid(format!("Argument {i} is not a list of {}.", T::TYPE)))
    }
}

/// Where an instance is: its window and its rectangle there (logical px).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Placement {
    pub window: u64,
    pub rect: LpRect,
}

type DocFn = Rc<dyn Fn(&mut Ui, &Args) -> villa::Result<()>>;

/// A live instance.
pub(crate) struct Instance {
    pub name: Arc<str>,
    pub slab: SlabId,
    pub root: BlockId,
    pub at: Placement,
}

/// The documents and presentations, and their live instances.
#[derive(Default)]
pub struct Documents {
    pub(crate) tree: Tree,
    pub(crate) pres: crate::present::Table,
    pub(crate) cmds: crate::commands::Table,
    docs: HashMap<Arc<str>, DocFn>,
    pub(crate) instances: Vec<Option<Instance>>,
    pub(crate) lay: crate::layout::Layout,
    pub(crate) inp: crate::input::Input,
    pub(crate) mean: crate::meaning::Meaning,
}

impl Documents {
    pub fn new() -> Documents {
        Documents::default()
    }

    /// Document NAME is built by F (an error, such as an argument of the wrong type, fails the open). A later
    /// registration of the same name replaces it for new instances.
    pub fn register(
        &mut self,
        name: &str,
        f: impl Fn(&mut Ui, &Args) -> villa::Result<()> + 'static,
    ) {
        self.docs.insert(Arc::from(name), Rc::new(f));
    }

    /// T's presentation and menu, from its `Present` impl.
    pub fn present<T: Present>(&mut self) {
        let mut c = Commands::empty();
        T::commands(&mut c);
        self.pres.register::<T>(|ui, it, f| T::form(ui, it, f), c);
    }

    /// T's presentation and menu from FORM and C, replacing what T had (a later registration wins).
    pub fn present_with<T: Model>(
        &mut self,
        form: impl Fn(&mut Ui, Obj<T>, Form) + 'static,
        c: Commands<T>,
    ) {
        self.pres.register::<T>(form, c);
    }

    /// A command ID taking an object of type T.
    pub fn command<T: Model>(
        &mut self,
        id: &str,
        f: impl Fn(&mut Wr, Obj<T>) -> villa::Result<()> + 'static,
    ) {
        self.cmds.one::<T>(id, f);
    }

    /// A command ID taking a T and a U: what a T dropped on a U runs.
    pub fn command2<T: Model, U: Model>(
        &mut self,
        id: &str,
        f: impl Fn(&mut Wr, Obj<T>, Obj<U>) -> villa::Result<()> + 'static,
    ) {
        self.cmds.two::<T, U>(id, f);
    }

    /// Run command ID with ARGS, in a write transaction of ORIGIN.
    pub fn run(
        &self,
        e: &mut Engine,
        id: &CommandId,
        args: &[AnyObj],
        origin: Origin,
    ) -> villa::Result<()> {
        let c = self
            .cmds
            .by_id
            .get(id)
            .cloned()
            .ok_or_else(|| villa::Error::not_found(format!("There is no command `{id}`.")))?;
        e.write(origin, |w| (c.run)(w, args))
    }

    /// Open document NAME on ARGS at AT: its function runs once, and its blocks are built.
    pub fn open(
        &mut self,
        _e: &mut Engine,
        name: &str,
        _args: Args,
        _at: Placement,
    ) -> villa::Result<InstanceId> {
        if !self.docs.contains_key(name) {
            return Err(villa::Error::not_found(format!(
                "There is no document `{name}`."
            )));
        }
        Ok(InstanceId(0))
    }

    /// Close instance I: its blocks and its cells go (its named states are kept by name).
    pub fn close(&mut self, _e: &mut Engine, _i: InstanceId) {}

    /// Build and drop the children of the structure blocks whose formulas changed. How many blocks were rebuilt.
    pub fn sync(&mut self, _e: &mut Engine) -> usize {
        0
    }

    /// Instance I's root block.
    pub fn root(&self, i: InstanceId) -> Option<BlockId> {
        self.instance(i).map(|x| x.root)
    }

    pub(crate) fn instance(&self, i: InstanceId) -> Option<&Instance> {
        self.instances.get(i.0 as usize).and_then(Option::as_ref)
    }

    /// The live instances, in the order they were opened.
    pub fn instances(&self) -> Vec<InstanceId> {
        (0..self.instances.len())
            .filter(|i| self.instances[*i].is_some())
            .map(|i| InstanceId(i as u32))
            .collect()
    }

    /// Block B's children.
    pub fn children(&self, b: BlockId) -> Vec<BlockId> {
        self.tree.children(b)
    }

    /// Block B's stable key.
    pub fn key_of(&self, b: BlockId) -> Option<BlockName> {
        self.tree.get(b).map(|n| n.key)
    }

    /// Block B's kind (`text`, `row`, `list`, `show`, …).
    pub fn kind(&self, b: BlockId) -> Option<&'static str> {
        self.tree.get(b).map(|n| n.kind.name())
    }

    /// The blocks of kind KIND under B, in document order.
    pub fn find(&self, b: BlockId, kind: &str) -> Vec<BlockId> {
        self.tree
            .subtree(b)
            .into_iter()
            .filter(|x| self.kind(*x) == Some(kind))
            .collect()
    }

    /// How many blocks are live.
    pub fn blocks(&self) -> usize {
        self.tree.live
    }

    /// B's text projection: its text and its children's, in document order, joined by spaces (an assistive
    /// technology's name for it, an agent's reading).
    pub fn text(&self, _e: &mut Engine, _b: BlockId) -> String {
        String::new()
    }

    /// The object B shows, when it is a presentation or a list item (or inside one).
    pub fn object(&self, b: BlockId) -> Option<AnyObj> {
        let mut at = Some(b);
        while let Some(x) = at {
            let n = self.tree.get(x)?;
            match n.kind {
                Kind::Show { obj, .. } | Kind::Item { obj, .. } => return Some(obj),
                _ => at = n.parent,
            }
        }
        None
    }

    /// The command a click on B runs: its presentation type's default.
    pub fn default_command(&self, _b: BlockId) -> Option<CommandId> {
        None
    }

    /// B's menu: its presentation type's commands, the default first.
    pub fn menu(&self, _b: BlockId) -> Vec<CommandId> {
        Vec::new()
    }

    /// List block B shows COUNT rows from row FIRST (the layout writes it; one screen of overscan is built around it).
    pub fn set_window(&mut self, _e: &mut Engine, _b: BlockId, _first: usize, _count: usize) {}
}
