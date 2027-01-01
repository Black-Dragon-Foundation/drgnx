//! The documents: the registry of document functions, presentations and typed commands, and the live instances with
//! their blocks. A document function runs once per instance ([`Documents::open`]); [`Documents::sync`] builds and drops
//! the children of `when`, `switch`, `each` and `list` as their formulas change, and the frame runs it.

use crate::focus::Same;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use bod::CommandId;
use tafl::{AnyList, AnyObj, Dyn, Engine, InstanceKey, Key, List, Model, Obj, Origin, SlabId, Wr};

use crate::block::{BlockId, BlockName, BuildItem, InstanceId, Kind, Tree};
use crate::layout::LpRect;
use crate::present::{Commands, Form, Present};
use crate::ui::Ui;
use crate::value::Val;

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

    /// An object whose type is known by name only (Luau's) as the next argument.
    pub(crate) fn with_any_obj(mut self, o: AnyObj) -> Args {
        self.0.push(Arg::Obj(o));
        self
    }

    /// A collection whose type is known by name only (Luau's) as the next argument.
    pub(crate) fn with_any_list(mut self, l: AnyList) -> Args {
        self.0.push(Arg::List(l));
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

    /// The arguments as a reader by name sees them (Luau's).
    pub(crate) fn dyns(&self) -> Vec<Dyn> {
        self.0
            .iter()
            .map(|a| match a {
                Arg::Obj(o) => Dyn::Obj(*o),
                Arg::List(l) => Dyn::List(*l),
            })
            .collect()
    }
}

/// Where an instance is: its window and its rectangle there (logical px).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Placement {
    pub window: u64,
    pub rect: LpRect,
}

pub(crate) type DocFn = Rc<dyn Fn(&mut Ui, &Args) -> villa::Result<()>>;

/// A live instance: its document's name, its slab, its root block, where it is, its key path (the named states'
/// path) and its arguments (a rebuild runs the document on them again).
pub(crate) struct Instance {
    pub name: Arc<str>,
    pub slab: SlabId,
    pub root: BlockId,
    pub at: Placement,
    pub path: Arc<[u32]>,
    pub args: Args,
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
    /// The types readable by name (`expose`): the one table, shared with every Luau state.
    pub(crate) types: Rc<RefCell<crate::lua::types::Types>>,
    /// The documents' text: the app's one document set, its views and excerpt sets (`crate::view`).
    pub(crate) text: crate::view::Texts,
    /// The states shared by every instance of a document (`Ui::state_shared`), kept across a rebuild.
    pub(crate) shared: crate::ui::Shared,
    /// The agent API's subscriptions and the log of commands that ran (`crate::agent`).
    pub(crate) agent: crate::agent::State,
}

impl Documents {
    pub fn new() -> Documents {
        Documents::default()
    }

    /// Documents whose text is TEXT (a store of the caller's: `Documents::with_store`).
    pub(crate) fn with_text(text: crate::view::Texts) -> Documents {
        Documents {
            text,
            ..Documents::default()
        }
    }

    /// The commands' titles by id (the host's registry): a button built in Rust says its command's title.
    pub fn set_command_titles(&mut self, titles: std::collections::HashMap<String, String>) {
        self.shared.titles = titles;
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

    /// Document NAME is registered (a view that a host embeds is made).
    pub fn has(&self, name: &str) -> bool {
        self.docs.contains_key(name)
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

    /// T's fields are readable by name (Luau's proxies), and `ui.match` and `ui.filter` work on its collections: a type
    /// a document's arguments or fields hold.
    pub fn expose<T: Model + Send + Sync>(&mut self) {
        self.types.borrow_mut().expose::<T>();
    }

    /// Document NAME is gone: no new instance opens it (the open ones stay as they are).
    pub fn unregister(&mut self, name: &str) {
        self.docs.remove(name);
    }

    /// The error of block B's formula, when its last run failed (a panic, a Luau error, the budget): it keeps its old
    /// value, and this is shown in place.
    pub fn error(&self, e: &Engine, b: BlockId) -> Option<String> {
        let id = match &self.tree.get(b)?.kind {
            Kind::Text {
                v: Val::Cell(f), ..
            } => f.id(),
            Kind::Icon(Val::Cell(f)) => f.id(),
            Kind::Canvas { draw, .. } => draw.id(),
            Kind::Place { at } => at.id(),
            _ => return None,
        };
        e.error(id).map(|x| x.message)
    }

    /// Build every live instance again from its document: its blocks and its cells are made again, and its named
    /// states are kept (a Luau reload, a presentation that changed). An instance whose document is gone, or fails,
    /// keeps nothing but its root; the error is logged.
    pub(crate) fn rebuild_all(&mut self, e: &mut Engine) {
        for i in 0..self.instances.len() {
            let Some(x) = self.instances[i].as_ref() else {
                continue;
            };
            let (name, root, path, old, args) = (
                x.name.clone(),
                x.root,
                x.path.clone(),
                x.slab,
                x.args.clone(),
            );
            self.drop_children(e, root);
            e.drop_slab(old);
            let slab = e.slab(InstanceKey {
                doc: name.clone(),
                path: path.clone(),
            });
            if let Some(x) = self.instances[i].as_mut() {
                x.slab = slab;
            }
            let Some(f) = self.docs.get(&name).cloned() else {
                tracing::warn!("the document `{name}` is gone; its instance is empty");
                continue;
            };
            let mut ui = Ui {
                e: &mut *e,
                tree: &mut self.tree,
                pres: &self.pres,
                slab,
                inst: InstanceId(i as u32),
                doc: name.clone(),
                path,
                parent: root,
                shared: &mut self.shared,
                docs: &self.docs,
                depth: 0,
            };
            if let Err(err) = f(&mut ui, &args) {
                tracing::warn!("the document `{name}` failed to build again: {err}");
            }
        }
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
        e: &mut Engine,
        name: &str,
        args: Args,
        at: Placement,
    ) -> villa::Result<InstanceId> {
        let f =
            self.docs.get(name).cloned().ok_or_else(|| {
                villa::Error::not_found(format!("There is no document `{name}`."))
            })?;
        let n = u32::try_from(self.instances.len())
            .map_err(|_| villa::Error::invalid("Too many documents are open.".to_string()))?;
        let inst = InstanceId(n);
        let doc: Arc<str> = Arc::from(name);
        let path: Arc<[u32]> = Arc::from(vec![n]);
        let slab = e.slab(InstanceKey {
            doc: doc.clone(),
            path: path.clone(),
        });
        let root = self.tree.add(inst, None, Kind::Root);
        let built = {
            let mut ui = Ui {
                e: &mut *e,
                tree: &mut self.tree,
                pres: &self.pres,
                slab,
                inst,
                doc: doc.clone(),
                path: path.clone(),
                parent: root,
                shared: &mut self.shared,
                docs: &self.docs,
                depth: 0,
            };
            f(&mut ui, &args)
        };
        if let Err(err) = built {
            self.drop_blocks(e, root);
            e.drop_slab(slab);
            return Err(err);
        }
        self.instances.push(Some(Instance {
            name: doc,
            slab,
            root,
            at,
            path,
            args,
        }));
        Ok(inst)
    }

    /// Move or resize instance I to AT (a window's resize): the next frame lays it out there.
    pub fn place(&mut self, i: InstanceId, at: Placement) -> villa::Result<()> {
        let x = self
            .instances
            .get_mut(i.0 as usize)
            .and_then(Option::as_mut)
            .ok_or_else(|| villa::Error::not_found("That document is not open."))?;
        x.at = at;
        Ok(())
    }

    /// Close instance I: its blocks and its cells go (its named states are kept by name).
    pub fn close(&mut self, e: &mut Engine, i: InstanceId) {
        let Some(x) = self.instances.get_mut(i.0 as usize).and_then(Option::take) else {
            return;
        };
        self.end_overlay(i);
        // the document is gone, not built again: its windows have no focus, and the next autofocus block takes it
        let tree = &self.tree;
        self.inp
            .focus
            .retain(|_, f| tree.get(f.block).is_none_or(|n| n.key.instance != i));
        self.drop_blocks(e, x.root);
        e.drop_slab(x.slab);
    }

    /// Build and drop the children of the structure blocks whose formulas changed (in document order, so a branch
    /// built here is synced in the same pass). How many blocks were built.
    pub fn sync(&mut self, e: &mut Engine) -> usize {
        let mut built = 0;
        // the arms that are built again while the focus is in them: the focus goes to the new blocks, after the pass
        let mut had_focus = Vec::new();
        let mut stack: Vec<BlockId> = self
            .instances
            .iter()
            .flatten()
            .map(|x| x.root)
            .rev()
            .collect();
        while let Some(b) = stack.pop() {
            had_focus.extend(self.focus_under(e, b));
            built += self.reconcile(e, b);
            if let Some(n) = self.tree.get(b) {
                stack.extend(n.children.iter().rev().copied());
            }
        }
        for (window, b, same, given, held) in had_focus {
            match held {
                Some(depth) => self.refocus_back(window, depth, b, &same, given),
                None => self.refocus(window, b, &same, given),
            }
        }
        built
    }

    /// The windows whose focus is under branch block B, when B is about to build another arm: the focus itself, and those
    /// that its overlays hold back (the last value: the place of the overlay, the lowest first). Each with what its block
    /// was, and whether it was given.
    fn focus_under(
        &self,
        e: &mut Engine,
        b: BlockId,
    ) -> Vec<(u64, BlockId, Same, bool, Option<usize>)> {
        let Some(Kind::Branch { key, shown, .. }) = self.tree.get(b).map(|n| &n.kind) else {
            return Vec::new();
        };
        if shown.is_none_or(|k| k == e.pull(*key)) {
            return Vec::new();
        }
        let under = self.tree.subtree(b);
        let now = self.inp.focus.iter().map(|(w, f)| (*w, *f, None));
        let back = self.inp.overlay.iter().flat_map(|(w, all)| {
            let held = all.iter().enumerate();
            held.filter_map(|(depth, o)| Some((*w, o.back?, Some(depth))))
        });
        now.chain(back)
            .filter(|(_, f, _)| under.contains(&f.block))
            .filter_map(|(window, f, held)| {
                Some((window, b, self.sameness(f.block)?, f.given, held))
            })
            .collect()
    }

    /// Bring structure block B's children to its formula: a branch to its key's arm, a list to its rows.
    fn reconcile(&mut self, e: &mut Engine, b: BlockId) -> usize {
        let Some(n) = self.tree.get(b) else {
            return 0;
        };
        match &n.kind {
            Kind::Branch {
                key, build, shown, ..
            } => {
                let (key, build, shown) = (*key, build.clone(), *shown);
                let k = e.pull(key);
                if shown == Some(k) {
                    return 0;
                }
                self.drop_children(e, b);
                if let Some(Kind::Branch { slab: Some(s), .. }) =
                    self.tree.get_mut(b).map(|n| &mut n.kind)
                {
                    let s = *s;
                    e.drop_slab(s);
                }
                let before = self.tree.live;
                let path = self.path_of(b);
                let slab = self.slab_for(e, b, path.clone());
                self.build_under(e, b, slab, path, |ui| build(ui, k));
                if let Some(Kind::Branch { shown, slab: s, .. }) =
                    self.tree.get_mut(b).map(|n| &mut n.kind)
                {
                    *shown = Some(k);
                    *s = Some(slab);
                }
                self.tree.live - before
            }
            Kind::Each {
                rows, build, items, ..
            } => {
                let (rows, build) = (*rows, build.clone());
                let old: HashMap<Key, BlockId> = items.iter().copied().collect();
                let want = e.pull(rows);
                let mut keep: HashMap<Key, BlockId> = HashMap::new();
                let mut order = Vec::with_capacity(want.len());
                let mut built = 0;
                for o in &want {
                    let k = o.key();
                    let id = match old.get(&k) {
                        Some(id) => *id,
                        None => {
                            built += 1;
                            self.build_item(e, b, *o, &build)
                        }
                    };
                    keep.insert(k, id);
                    order.push((k, id));
                }
                for (k, id) in &old {
                    if !keep.contains_key(k) {
                        self.drop_blocks(e, *id);
                    }
                }
                if let Some(n) = self.tree.get_mut(b) {
                    n.children = order.iter().map(|(_, id)| *id).collect();
                    if let Kind::Each { items, .. } = &mut n.kind {
                        *items = order;
                    }
                }
                built
            }
            _ => 0,
        }
    }

    /// Item O of list block B, built by BUILD in a slab of its own (its key path names the object).
    fn build_item(&mut self, e: &mut Engine, b: BlockId, o: AnyObj, build: &BuildItem) -> BlockId {
        let k = o.key().0;
        let mut path = self.path_of(b).to_vec();
        path.extend([(k >> 32) as u32, k as u32]);
        let path: Arc<[u32]> = Arc::from(path);
        let slab = self.slab_for(e, b, path.clone());
        let inst = self
            .tree
            .get(b)
            .map(|n| n.key.instance)
            .unwrap_or(InstanceId(0));
        let id = self.tree.add(inst, Some(b), Kind::Item { obj: o, slab });
        self.build_under(e, id, slab, path, |ui| build(ui, o));
        id
    }

    /// A slab for blocks under B, at PATH.
    fn slab_for(&self, e: &mut Engine, b: BlockId, path: Arc<[u32]>) -> SlabId {
        e.slab(InstanceKey {
            doc: self.doc_of(b),
            path,
        })
    }

    /// Build F's blocks under B, their cells in SLAB, their named states at PATH.
    fn build_under(
        &mut self,
        e: &mut Engine,
        b: BlockId,
        slab: SlabId,
        path: Arc<[u32]>,
        f: impl FnOnce(&mut Ui),
    ) {
        let inst = self
            .tree
            .get(b)
            .map(|n| n.key.instance)
            .unwrap_or(InstanceId(0));
        let doc = self.doc_of(b);
        let mut ui = Ui {
            e,
            tree: &mut self.tree,
            pres: &self.pres,
            slab,
            inst,
            doc,
            path,
            parent: b,
            shared: &mut self.shared,
            docs: &self.docs,
            depth: 0,
        };
        f(&mut ui);
    }

    /// The document name of B's instance.
    pub(crate) fn doc_of(&self, b: BlockId) -> Arc<str> {
        self.tree
            .get(b)
            .and_then(|n| self.instance(n.key.instance))
            .map(|x| x.name.clone())
            .unwrap_or_else(|| Arc::from(""))
    }

    /// The key path of the blocks under B: its instance's, then the key of each list item above B.
    fn path_of(&self, b: BlockId) -> Arc<[u32]> {
        let mut keys = Vec::new();
        let mut at = Some(b);
        let mut inst = None;
        while let Some(x) = at {
            let Some(n) = self.tree.get(x) else { break };
            if let Kind::Item { obj, .. } = n.kind {
                let k = obj.key().0;
                keys.push([(k >> 32) as u32, k as u32]);
            }
            inst = Some(n.key.instance);
            at = n.parent;
        }
        let mut path = inst
            .and_then(|i| self.instance(i))
            .map(|x| x.path.to_vec())
            .unwrap_or_default();
        for k in keys.iter().rev() {
            path.extend(k);
        }
        Arc::from(path)
    }

    /// Drop B's children (and everything under them, with their slabs).
    fn drop_children(&mut self, e: &mut Engine, b: BlockId) {
        for c in self.tree.children(b) {
            self.drop_blocks(e, c);
        }
    }

    /// Drop B and everything under it: their blocks go, and the slabs of their branches, items and presentations.
    pub(crate) fn drop_blocks(&mut self, e: &mut Engine, b: BlockId) {
        let parent = self.tree.get(b).and_then(|n| n.parent);
        for x in self.tree.subtree(b).into_iter().rev() {
            if let Some(n) = self.tree.remove(x) {
                match n.kind {
                    Kind::Branch { slab: Some(s), .. }
                    | Kind::Item { slab: s, .. }
                    | Kind::Show { slab: Some(s), .. } => e.drop_slab(s),
                    _ => {}
                }
            }
        }
        if let Some(p) = parent.and_then(|p| self.tree.get_mut(p)) {
            p.children.retain(|c| *c != b);
        }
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

    /// Block B and the ones that it stands in, the innermost first.
    pub fn above(&self, b: BlockId) -> Vec<BlockId> {
        let parent = |b: &BlockId| self.tree.get(*b).and_then(|n| n.parent);
        std::iter::successors(Some(b), parent).collect()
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
    pub fn text(&self, e: &mut Engine, b: BlockId) -> String {
        let mut parts = Vec::new();
        for x in self.tree.subtree(b) {
            if let Some(t) = self.own_text(e, x)
                && !t.is_empty()
            {
                parts.push(t);
            }
        }
        parts.join(" ")
    }

    /// The rows that the view blocks under B drew in the last frame, in order: the code a user sees there. The empty line
    /// after a view's last newline is left out, and so is a view of words, which is a field and no code.
    pub fn rows_under(&self, b: BlockId) -> Vec<String> {
        let is_field = |b: BlockId| {
            let kind = self.tree.get(b).map(|n| &n.kind);
            matches!(kind, Some(Kind::View(v)) if v.gutter == crate::view::Gutter::Words)
        };
        self.tree
            .subtree(b)
            .into_iter()
            .filter(|x| !is_field(*x))
            .filter_map(|x| self.text.drawn.get(&x))
            .flat_map(|d| &d.rows[..d.rows.len() - usize::from(d.tail)])
            .map(|row| row.1.clone())
            .collect()
    }

    /// Block B's own text (not its children's): a text's value, a button's label, a field's value.
    pub(crate) fn own_text(&self, e: &mut Engine, b: BlockId) -> Option<String> {
        match &self.tree.get(b)?.kind {
            Kind::Text { v, .. } => Some(v.pull(e)),
            Kind::Button { label, .. } => Some(label.clone()),
            Kind::Input { state } if !self.tree.get(b)?.mods.secret => Some(e.peek(*state)),
            _ => None,
        }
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
    pub fn default_command(&self, b: BlockId) -> Option<CommandId> {
        self.default_of(self.object(b)?)
    }

    /// B's menu: its presentation type's commands, the default first.
    pub fn menu(&self, b: BlockId) -> Vec<CommandId> {
        self.object(b).map(|o| self.menu_of(o)).unwrap_or_default()
    }

    /// The default command of O's type.
    pub(crate) fn default_of(&self, o: AnyObj) -> Option<CommandId> {
        self.pres.by_type.get(o.ty())?.default.clone()
    }

    /// O's type's commands, the default first.
    pub(crate) fn menu_of(&self, o: AnyObj) -> Vec<CommandId> {
        self.pres
            .by_type
            .get(o.ty())
            .map(|p| p.menu.clone())
            .unwrap_or_default()
    }

    /// List block B shows COUNT rows from row FIRST (the layout writes it; one screen of overscan is built around it).
    pub fn set_window(&mut self, e: &mut Engine, b: BlockId, first: usize, count: usize) {
        if let Some(Kind::Each { view, .. }) = self.tree.get(b).map(|n| &n.kind) {
            let view = *view;
            e.write(Origin::User, |w| view.set(w, (first, count)));
        }
    }

    /// Column B has the room NOW ([`crate::Ui::room`]; the layout writes it).
    pub(crate) fn set_room(&mut self, e: &mut Engine, b: BlockId, now: (usize, usize)) {
        if let Some(room) = self.tree.get(b).and_then(|n| n.mods.room.clone()) {
            e.write(Origin::User, |w| room.now.set(w, now));
        }
    }

    /// List B has NOW below its view ([`crate::Ui::code_reader`]; the layout writes it).
    pub(crate) fn set_rest(&mut self, e: &mut Engine, b: BlockId, now: (usize, bool)) {
        if let Some(rest) = self.tree.get(b).and_then(|n| n.mods.rest) {
            e.write(Origin::User, |w| rest.now.set(w, now));
        }
    }
}
