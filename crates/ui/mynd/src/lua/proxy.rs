//! Proxies and formulas. A model object, a collection and a state table reach Luau as proxies: empty tables whose
//! metatable (locked: `getmetatable` gives a string) names the handle behind them. Reading a proxy (`f.name`, `#list`,
//! `s.q`) goes to the reader of the formula being run, which reads through the engine's `Rd` and so records the read;
//! with no formula running, a read raises. `rawget`, `rawset`, `rawlen` and `rawequal` on a proxy raise.
//!
//! A formula runs its Luau function with the reader set and the 8 ms budget armed: 8 ms of the UI thread's CPU time in
//! Luau itself. A wait for a core (a loaded machine) uses none of it, and neither does a read of a proxy (the engine's
//! own work, timed and given back). A Luau error (the budget's, a write, a raw read) ends the run as a panic of the
//! formula: the engine keeps the old value and the error, shown in place.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use mlua::{Function, Lua as Vm, Table, Value, VmState};
use stund::real::thread_cpu;
use tafl::{AnyList, AnyObj, CellId, Dyn, Key, Rd, State};

use super::types::Types;

/// How long one formula's Luau may run: the thread's CPU time, as it bounds CPU work, never a wait.
pub(crate) const BUDGET: Duration = Duration::from_millis(8);

/// How many proxies are made before the first sweep of the slots; a sweep sets the next at twice the proxies alive.
const SWEEP_FROM: usize = 256;

/// The registry key of the reader of the formula being run.
const READER: &str = "drgnx.reader";

/// A field of a state table: a named state of the field's first value's type.
#[derive(Clone, Copy)]
pub(crate) enum StateH {
    Str(State<String>),
    Num(State<f64>),
    Bool(State<bool>),
    /// How many steps of its width and its height a `ui.room` has reached: read only, and it reads as the first.
    Room(State<(usize, usize)>),
}

impl StateH {
    fn id(self) -> CellId {
        match self {
            StateH::Str(s) => s.id(),
            StateH::Num(s) => s.id(),
            StateH::Bool(s) => s.id(),
            StateH::Room(s) => s.id(),
        }
    }
}

/// What a proxy stands for.
#[derive(Clone, Copy)]
pub(crate) enum Handle {
    Obj(AnyObj),
    List(AnyList),
    State(StateH),
}

#[derive(Clone, Hash, PartialEq, Eq)]
enum HKey {
    Obj(Key, &'static str),
    List(AnyList),
    State(CellId),
}

/// One Luau state's proxies and its formula machinery.
pub(crate) struct Ctx {
    pub vm: Vm,
    pub types: Rc<RefCell<Types>>,
    /// The slots: a freed one is `None` and waits in `free`.
    handles: RefCell<Vec<Option<(HKey, Handle)>>>,
    free: RefCell<Vec<usize>>,
    slots: RefCell<HashMap<HKey, usize>>,
    /// The proxies that are alive in Luau (weak keys: a collected proxy leaves it), so a sweep knows which slots are
    /// named.
    live: Table,
    /// How many proxies were made since the last sweep, and how many make the next one.
    made: Cell<usize>,
    next_sweep: Cell<usize>,
    /// The thread CPU time at which the running formula's budget ends (none outside a formula).
    deadline: Rc<Cell<Option<Duration>>>,
    /// The length of the budget now armed (the stop's message names it).
    limit: Rc<Cell<Duration>>,
    /// What went wrong in builds that have nowhere to report it (a list's item, a presentation, an empty name): the
    /// owner of the state takes them ([`Ctx::take_problems`]).
    problems: RefCell<Vec<String>>,
    /// The commands' titles by id (the registry's), for a control built with no name.
    titles: RefCell<HashMap<String, String>>,
    /// The proxies' metamethods: made once.
    index: Function,
    newindex: Function,
    len: Function,
}

impl Ctx {
    pub fn new(vm: Vm, types: Rc<RefCell<Types>>) -> mlua::Result<Rc<Ctx>> {
        let deadline: Rc<Cell<Option<Duration>>> = Rc::new(Cell::new(None));
        let d = deadline.clone();
        let limit: Rc<Cell<Duration>> = Rc::new(Cell::new(BUDGET));
        let l = limit.clone();
        vm.set_interrupt(move |_| match d.get() {
            Some(at) if thread_cpu() >= at => Err(mlua::Error::runtime(format!(
                "the function ran past its {} ms budget and was stopped",
                l.get().as_millis()
            ))),
            _ => Ok(VmState::Continue),
        });
        let index = vm.create_function(|lua, (t, k): (Table, Value)| read(lua, t, k))?;
        let len = vm.create_function(|lua, t: Table| read(lua, t, Value::Nil))?;
        let newindex = vm.create_function(|_, (_t, k, _v): (Table, Value, Value)| {
            let field = match &k {
                Value::String(s) => s.to_str()?.to_string(),
                _ => String::from("?"),
            };
            Err::<(), _>(mlua::Error::runtime(format!(
                "a formula may not write state (`.{field} = …`): a write comes from a field or a command"
            )))
        })?;
        for raw in ["rawget", "rawset", "rawlen", "rawequal"] {
            let old: Function = vm.globals().get(raw)?;
            let guard = vm.create_function(move |_, args: mlua::MultiValue| {
                let proxied = args
                    .iter()
                    .any(|v| matches!(v, Value::Table(t) if is_proxy(t)));
                if proxied {
                    return Err(mlua::Error::runtime(format!(
                        "`{raw}` on a proxy: read its fields as `t.name`"
                    )));
                }
                old.call::<mlua::MultiValue>(args)
            })?;
            vm.globals().set(raw, guard)?;
        }
        let live = vm.create_table()?;
        let weak = vm.create_table()?;
        weak.raw_set("__mode", "k")?;
        live.set_metatable(Some(weak))?;
        Ok(Rc::new(Ctx {
            vm,
            types,
            handles: RefCell::new(Vec::new()),
            free: RefCell::new(Vec::new()),
            slots: RefCell::new(HashMap::new()),
            live,
            made: Cell::new(0),
            next_sweep: Cell::new(SWEEP_FROM),
            deadline,
            limit,
            problems: RefCell::new(Vec::new()),
            titles: RefCell::new(HashMap::new()),
            index,
            newindex,
            len,
        }))
    }

    /// A problem of a build that cannot raise it (kept once).
    pub fn note(&self, what: String) {
        let mut p = self.problems.borrow_mut();
        if !p.contains(&what) {
            p.push(what);
        }
    }

    /// The titles of the commands by id.
    pub fn set_titles(&self, titles: HashMap<String, String>) {
        *self.titles.borrow_mut() = titles;
    }

    /// Command CMD's title, or its id when the registry has none.
    pub fn title_of(&self, cmd: &str) -> String {
        self.titles
            .borrow()
            .get(cmd)
            .cloned()
            .unwrap_or_else(|| cmd.to_owned())
    }

    /// The problems noted since the last call.
    pub fn take_problems(&self) -> Vec<String> {
        std::mem::take(&mut *self.problems.borrow_mut())
    }

    /// F under a budget of LIMIT of the thread's CPU time (a build that runs past it is stopped, and says so as a
    /// problem); the old budget is back after.
    pub fn bounded<T>(&self, limit: Duration, f: impl FnOnce() -> T) -> T {
        let (old, old_limit) = (
            self.deadline.replace(thread_cpu().checked_add(limit)),
            self.limit.replace(limit),
        );
        let out = f();
        self.deadline.set(old);
        self.limit.set(old_limit);
        out
    }

    /// The slot of handle H (one per object, collection or state).
    fn slot(&self, k: HKey, h: Handle) -> usize {
        if let Some(s) = self.slots.borrow().get(&k) {
            return *s;
        }
        let mut hs = self.handles.borrow_mut();
        let s = match self.free.borrow_mut().pop() {
            Some(s) => {
                hs[s] = Some((k.clone(), h));
                s
            }
            None => {
                hs.push(Some((k.clone(), h)));
                hs.len() - 1
            }
        };
        self.slots.borrow_mut().insert(k, s);
        s
    }

    /// The slots in use now: how many handles the proxies alive in Luau name.
    pub fn live_handles(&self) -> usize {
        self.handles.borrow().iter().flatten().count()
    }

    /// Frees every slot that no proxy alive in Luau names. It runs after a full collection, so a proxy that is gone is
    /// gone from `live`. The caller has registered the proxy that asked for the sweep, and every slot taken by `slot`
    /// is named by a proxy before the next sweep (a sweep runs only when a proxy is registered).
    pub fn sweep(&self) -> mlua::Result<()> {
        self.vm.gc_collect()?;
        let mut named = std::collections::HashSet::new();
        let mut alive = 0usize;
        for pair in self.live.pairs::<Table, bool>() {
            let (t, _) = pair?;
            alive += 1;
            let Some(mt) = t.metatable() else { continue };
            if let Some(s) = mt.raw_get::<Option<usize>>("__slot")? {
                named.insert(s);
            }
            if let Some(f) = mt.raw_get::<Option<Table>>("__fields")? {
                for pair in f.pairs::<String, usize>() {
                    named.insert(pair?.1);
                }
            }
        }
        let mut hs = self.handles.borrow_mut();
        let (mut slots, mut free) = (self.slots.borrow_mut(), self.free.borrow_mut());
        for (s, h) in hs.iter_mut().enumerate() {
            if h.is_some() && !named.contains(&s) {
                if let Some((k, _)) = h.take() {
                    slots.remove(&k);
                }
                free.push(s);
            }
        }
        self.made.set(alive);
        self.next_sweep.set((alive * 2).max(SWEEP_FROM));
        Ok(())
    }

    fn proxy(&self, kind: &str, slot: Option<usize>, fields: Option<Table>) -> mlua::Result<Table> {
        let t = self.vm.create_table()?;
        let mt = self.vm.create_table()?;
        mt.raw_set("__proxy", kind)?;
        if let Some(s) = slot {
            mt.raw_set("__slot", s)?;
        }
        if let Some(f) = fields {
            mt.raw_set("__fields", f)?;
        }
        mt.raw_set("__index", self.index.clone())?;
        mt.raw_set("__newindex", self.newindex.clone())?;
        mt.raw_set("__len", self.len.clone())?;
        mt.raw_set("__metatable", "locked")?;
        t.set_metatable(Some(mt))?;
        self.live.raw_set(t.clone(), true)?;
        self.made.set(self.made.get() + 1);
        if self.made.get() >= self.next_sweep.get() {
            self.sweep()?;
        }
        Ok(t)
    }

    pub fn obj(&self, o: AnyObj) -> mlua::Result<Table> {
        let s = self.slot(HKey::Obj(o.key(), o.ty()), Handle::Obj(o));
        self.proxy("obj", Some(s), None)
    }

    pub fn list(&self, l: AnyList) -> mlua::Result<Table> {
        let s = self.slot(HKey::List(l), Handle::List(l));
        self.proxy("list", Some(s), None)
    }

    /// A state table of FIELDS.
    pub fn state(&self, fields: &[(String, StateH)]) -> mlua::Result<Table> {
        let f = self.vm.create_table()?;
        for (name, h) in fields {
            f.raw_set(
                name.as_str(),
                self.slot(HKey::State(h.id()), Handle::State(*h)),
            )?;
        }
        self.proxy("state", None, Some(f))
    }

    /// The handle behind proxy T (a state table's handle is its field FIELD's).
    pub fn handle(&self, t: &Table, field: Option<&str>) -> Option<Handle> {
        let mt = t.metatable()?;
        let slot: Option<usize> = match field {
            Some(f) => mt
                .raw_get::<Option<Table>>("__fields")
                .ok()
                .flatten()?
                .raw_get(f)
                .ok()?,
            None => mt.raw_get("__slot").ok()?,
        };
        slot.and_then(|s| {
            self.handles
                .borrow()
                .get(s)
                .and_then(|x| x.as_ref())
                .map(|(_, h)| *h)
        })
    }

    /// Dyn D as a Luau value.
    pub fn to_lua(&self, d: Dyn) -> mlua::Result<Value> {
        Ok(match d {
            Dyn::Nil => Value::Nil,
            Dyn::Bool(b) => Value::Boolean(b),
            Dyn::Num(n) => Value::Number(n),
            Dyn::Str(s) => Value::String(self.vm.create_string(&*s)?),
            Dyn::Obj(o) => Value::Table(self.obj(o)?),
            Dyn::List(l) => Value::Table(self.list(l)?),
        })
    }

    /// F with R as the reader of every proxy read (the formula being run); the outer reader is back after.
    pub fn with_reader<T>(&self, r: &Rd, f: impl FnOnce() -> mlua::Result<T>) -> mlua::Result<T> {
        self.vm.scope(|s| {
            let rd = s.create_function(|lua, (t, k): (Table, Value)| {
                // the engine's work for the read is not the formula's Luau: its CPU time is given back
                let t0 = thread_cpu();
                let out = self.read_in(lua, r, &t, k);
                if let Some(at) = self.deadline.get() {
                    self.deadline
                        .set(Some(at + thread_cpu().saturating_sub(t0)));
                }
                out
            })?;
            let old: Value = self.vm.named_registry_value(READER)?;
            self.vm.set_named_registry_value(READER, rd)?;
            let out = f();
            self.vm.set_named_registry_value(READER, old)?;
            out
        })
    }

    /// Run RUN (a call of Luau) as a formula read through R, under the budget. An error ends the run as the formula's
    /// panic: the engine keeps the old value and shows the error in place.
    pub fn formula<T>(&self, r: &Rd, run: impl FnOnce() -> mlua::Result<T>) -> T {
        let outer = self.deadline.replace(thread_cpu().checked_add(BUDGET));
        let out = self.with_reader(r, run);
        self.deadline.set(outer);
        match out {
            Ok(v) => v,
            Err(e) => std::panic::resume_unwind(Box::new(message(&e))),
        }
    }

    /// A read of proxy T's KEY through R (`nil`: its length).
    fn read_in(&self, lua: &Vm, r: &Rd, t: &Table, k: Value) -> mlua::Result<Value> {
        let mt = t
            .metatable()
            .ok_or_else(|| mlua::Error::runtime("not a proxy"))?;
        let kind: String = mt.raw_get("__proxy")?;
        let name = match &k {
            Value::String(s) => Some(s.to_str()?.to_string()),
            _ => None,
        };
        match kind.as_str() {
            "state" => {
                let f =
                    name.ok_or_else(|| mlua::Error::runtime("a state table's fields have names"))?;
                Ok(match self.handle(t, Some(&f)) {
                    Some(Handle::State(StateH::Str(s))) => {
                        Value::String(lua.create_string(s.get(r))?)
                    }
                    Some(Handle::State(StateH::Num(s))) => Value::Number(s.get(r)),
                    Some(Handle::State(StateH::Bool(s))) => Value::Boolean(s.get(r)),
                    Some(Handle::State(StateH::Room(s))) => Value::Number(s.get(r).0 as f64),
                    _ => Value::Nil,
                })
            }
            "list" => {
                let Some(Handle::List(l)) = self.handle(t, None) else {
                    return Ok(Value::Nil);
                };
                match k {
                    Value::Nil => Ok(Value::Number(l.len(r) as f64)),
                    Value::Number(n) if n >= 1.0 => {
                        let i = n as usize - 1;
                        match l.window(r, i..i + 1).first() {
                            Some(o) => Ok(Value::Table(self.obj(*o)?)),
                            None => Ok(Value::Nil),
                        }
                    }
                    Value::Integer(n) if n >= 1 => {
                        let i = usize::try_from(n - 1).unwrap_or(usize::MAX);
                        match l.window(r, i..i.saturating_add(1)).first() {
                            Some(o) => Ok(Value::Table(self.obj(*o)?)),
                            None => Ok(Value::Nil),
                        }
                    }
                    _ => Ok(Value::Nil),
                }
            }
            _ => {
                let Some(Handle::Obj(o)) = self.handle(t, None) else {
                    return Ok(Value::Nil);
                };
                let f =
                    name.ok_or_else(|| mlua::Error::runtime("an object's fields have names"))?;
                let ty = self.types.borrow().get(o.ty()).ok_or_else(|| {
                    mlua::Error::runtime(format!("the type `{}` is not exposed", o.ty()))
                })?;
                match (ty.read)(r, o.model_ref(), &f) {
                    Some(d) => self.to_lua(d),
                    None => Err(mlua::Error::runtime(format!(
                        "`{}` has no field `{f}`",
                        o.ty()
                    ))),
                }
            }
        }
    }
}

/// Whether T is a proxy.
fn is_proxy(t: &Table) -> bool {
    t.metatable().is_some_and(|mt| {
        mt.raw_get::<Option<String>>("__proxy")
            .ok()
            .flatten()
            .is_some()
    })
}

/// A proxy's read: through the reader of the formula being run, else an error.
fn read(lua: &Vm, t: Table, k: Value) -> mlua::Result<Value> {
    match lua.named_registry_value::<Option<Function>>(READER)? {
        Some(rd) => rd.call((t, k)),
        None => Err(mlua::Error::runtime(
            "a proxy is read only inside a function the UI runs (`ui.text(function() … end)`)",
        )),
    }
}

/// A Luau error's message, without the traceback's noise.
pub(crate) fn message(e: &mlua::Error) -> String {
    match e {
        mlua::Error::CallbackError { cause, .. } => message(cause),
        mlua::Error::RuntimeError(m) | mlua::Error::SyntaxError { message: m, .. } => m.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// The budget's promise, counted and not timed: a loop does not go round again once 8 ms of the thread's CPU time are
    /// used. A loaded machine changes how long that takes, never the count.
    #[test]
    fn a_loop_goes_round_no_more_once_its_budget_is_used() {
        let pool = Arc::new(saman::Executor::new(1).unwrap());
        let mut e = tafl::Engine::new(pool, Arc::new(stund::Manual::default()));
        let ctx = Ctx::new(Vm::new(), crate::Documents::new().types.clone()).unwrap();
        let first = Rc::new(Cell::new(None));
        let late = Rc::new(Cell::new(0));
        let (from, over) = (first.clone(), late.clone());
        // the budget is armed before the first round, so 8 ms after that round it is used; the loop ends by itself when
        // nothing stops it
        let round = ctx
            .vm
            .create_function(move |_, ()| {
                let now = thread_cpu();
                let start = from.get().unwrap_or(now);
                from.set(Some(start));
                if now >= start + Duration::from_millis(8) {
                    over.set(over.get() + 1);
                }
                Ok(over.get() < 2)
            })
            .unwrap();
        ctx.vm.globals().set("round", round).unwrap();
        let spin = ctx.vm.load("while round() do end").into_function().unwrap();
        let slab = e.slab(tafl::InstanceKey {
            doc: Arc::from("loop"),
            path: Arc::from(&[][..]),
        });
        let f = e.formula(slab, tafl::Stage::Formula, move |r| {
            ctx.formula(r, || spin.call::<bool>(()))
        });
        let before = thread_cpu();
        let err = e.try_pull(f).expect_err("nothing stopped the loop");
        assert!(err.message.contains("8 ms"), "{}", err.message);
        assert!(first.get().is_some(), "the loop never ran");
        assert!(late.get() <= 1, "the loop went on past its budget");
        assert!(
            thread_cpu() - before >= Duration::from_millis(8),
            "the loop was stopped before its budget was used"
        );
    }
}
