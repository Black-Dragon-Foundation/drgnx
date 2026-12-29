//! The Luau host: mlua with the `luau` feature, `sandbox(true)`, no way out of the sandbox (no `io`, `require`,
//! `loadstring`, `dofile`, no `os.execute`), a memory limit and an interrupt callback that enforces a step budget.
//! The API's functions are bound by the generated `install_luau`, whose tables are read-only; a script's errors come
//! back as villa errors. Everything that runs script code goes through [`LuauHost`]'s methods, each of which renews the
//! budget and says for whom the call is.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use bod::Origin;
use mlua::{Lua, Table, VmState};

use crate::generated::Api;
use crate::generated::drgnx_api_v0_2_0::entry::{Answer, AnsweredHow, Outcome};
use crate::generated::drgnx_api_v0_2_0::exports::entry;
use crate::generated::drgnx_api_v0_2_0::types::Error;
use crate::generated::rt::HandleTable;
use crate::{Asked, Caller, Ends, Health, Limits, Stop};

/// A Luau state with the API installed, for one extension.
pub struct LuauHost {
    lua: Lua,
    steps: Rc<Cell<u64>>,
    deadline: Rc<Cell<Option<Duration>>>,
    caller: Arc<RwLock<Caller>>,
    limits: Limits,
    health: Health,
    /// Whether the extension was off when the running code began: a stop ends what ran before it, and what starts after
    /// it runs, with each call into the API refused.
    began_off: Rc<Cell<bool>>,
    /// The number of the last call that the host gave one.
    calls: std::cell::Cell<u64>,
    /// the extension's resource handles, held to `limits.handles`
    handles: Arc<Mutex<HandleTable>>,
    /// drops every handle and tells the editor (see [`LuauHost::unload`])
    unload: Box<dyn Fn() -> usize>,
}

/// A failed script as a villa error: the script's own text is the detail.
pub fn script_error(e: mlua::Error) -> villa::Error {
    villa::Error::invalid("A script failed.").with_detail(e.to_string())
}

/// What a script must not have: the standard library's doors to files, processes and other code.
const GLOBALS_REMOVED: &[&str] = &["io", "dofile", "loadfile", "loadstring", "require"];
const OS_REMOVED: &[&str] = &[
    "execute",
    "exit",
    "remove",
    "rename",
    "tmpname",
    "getenv",
    "setlocale",
];

impl LuauHost {
    /// A state for EXTENSION with the API installed, sandboxed, held to LIMITS: every call may take `limits.steps`
    /// interrupt steps (a call or a loop edge each), and the state may hold `limits.memory_bytes` more than it starts
    /// with.
    pub fn new<A: Api + Ends + Send + 'static>(
        api: &Arc<Mutex<A>>,
        extension: &str,
        limits: Limits,
    ) -> villa::Result<Self> {
        crate::valid_extension_name(extension)?;
        let lua = Lua::new();
        let globals = lua.globals();
        for name in GLOBALS_REMOVED {
            globals.set(*name, mlua::Value::Nil).map_err(script_error)?;
        }
        if let Ok(os) = globals.get::<Table>("os") {
            for name in OS_REMOVED {
                os.set(*name, mlua::Value::Nil).map_err(script_error)?;
            }
        }
        let caller = Arc::new(RwLock::new(Caller {
            extension: extension.to_string(),
            origin: Origin::Extension(extension.to_string()),
            host: crate::HostKind::Luau,
            place: None,
            call: 0,
            via: Vec::new(),
        }));
        let handles = Arc::new(Mutex::new(HandleTable::new(limits.handles)));
        crate::generated::install_luau(&lua, api, &caller, &handles, limits.max_list)
            .map_err(script_error)?;
        lua.sandbox(true).map_err(script_error)?;
        lua.set_memory_limit(lua.used_memory() + limits.memory_bytes)
            .map_err(script_error)?;
        let steps = Rc::new(Cell::new(0));
        let counter = Rc::clone(&steps);
        let budget = limits.steps;
        let deadline = Rc::new(Cell::new(None));
        let due = Rc::clone(&deadline);
        let health = Health::new(api, extension, limits.failures);
        let stop = health.stop.clone();
        let began_off = Rc::new(Cell::new(false));
        let off = Rc::clone(&began_off);
        lua.set_interrupt(move |_| {
            if stop.stopped() && !off.get() {
                return Err(mlua::Error::runtime("the extension was stopped"));
            }
            counter.set(counter.get() + 1);
            if counter.get() > budget {
                return Err(mlua::Error::runtime("the script used up its step budget"));
            }
            // the clock every 256th step: a script that waits in a long loop of cheap steps is stopped by time too
            if counter.get().is_multiple_of(256) && due.get().is_some_and(|d| stund::now() >= d) {
                return Err(mlua::Error::runtime("the script used up its time"));
            }
            Ok(VmState::Continue)
        });
        let unload = {
            let (api, caller, handles) =
                (Arc::clone(api), Arc::clone(&caller), Arc::clone(&handles));
            Box::new(move || crate::generated::drain_handles(&api, &caller, &handles))
        };
        Ok(Self {
            lua,
            steps,
            deadline,
            caller,
            limits,
            health,
            began_off,
            calls: std::cell::Cell::new(0),
            handles,
            unload,
        })
    }

    /// Unload the extension: every resource handle it still holds is dropped and the editor is told once of each. How
    /// many. Done when the host is dropped too; a second call finds nothing.
    pub fn unload(&self) -> usize {
        (self.unload)()
    }

    /// The extension's table of resource handles.
    pub fn handles(&self) -> &Arc<Mutex<HandleTable>> {
        &self.handles
    }

    /// The flag that ends this extension.
    pub fn stop_flag(&self) -> Stop {
        self.health.stop.clone()
    }

    /// ASKED with a number: its own, or the next one.
    fn numbered(&self, asked: impl Into<Asked>) -> Asked {
        let mut asked = asked.into();
        if asked.call == 0 {
            self.calls.set(self.calls.get() + 1);
            asked.call = self.calls.get();
        }
        asked
    }

    /// F with the step budget renewed and the call made as ASKED: an agent that has the extension act is the origin of
    /// what the extension then does, and each right is judged by the place. A failure is a villa error.
    fn guarded<T>(
        &self,
        asked: Asked,
        f: impl FnOnce(&Lua) -> mlua::Result<T>,
    ) -> villa::Result<T> {
        self.steps.set(0);
        self.deadline.set(Some(
            stund::now() + Duration::from_millis(self.limits.ticks),
        ));
        self.began_off.set(self.health.stop.stopped());
        let before = self.enter(asked);
        let r = f(&self.lua);
        self.enter(before);
        self.deadline.set(None);
        r.map_err(script_error)
    }

    /// [`Self::guarded`] for a call of one of the extension's exports: none when it is off, and its failures count.
    fn export<T>(&self, asked: Asked, f: impl FnOnce(&Lua) -> mlua::Result<T>) -> villa::Result<T> {
        self.health.admit()?;
        let r = self.guarded(asked, f);
        self.health.count(r)
    }

    fn enter(&self, asked: Asked) -> Asked {
        let mut c = match self.caller.write() {
            Ok(c) => c,
            Err(p) => p.into_inner(),
        };
        c.enter(asked)
    }

    /// Run SRC (the extension's code, or a test's) for ASKED.
    pub fn exec(&self, asked: impl Into<Asked>, name: &str, src: &str) -> villa::Result<()> {
        self.guarded(self.numbered(asked), |lua| {
            lua.load(src).set_name(name).exec()
        })
    }

    /// Load a chunk that returns the extension table (its exported functions).
    pub fn load(&self, asked: impl Into<Asked>, name: &str, src: &str) -> villa::Result<Table> {
        self.guarded(self.numbered(asked), |lua| {
            lua.load(src).set_name(name).eval::<Table>()
        })
    }

    /// The extension's `init`.
    pub fn init(&self, asked: impl Into<Asked>, ext: &Table) -> villa::Result<()> {
        self.export(self.numbered(asked), |lua| entry::luau_init(lua, ext))
    }

    /// The extension's `run` of the command NAME, with ARGS (JSON text), at the place of ASKED.
    pub fn run(
        &self,
        asked: impl Into<Asked>,
        ext: &Table,
        name: &str,
        args: &str,
    ) -> villa::Result<Result<(), Error>> {
        let asked = self.numbered(asked);
        let call = asked.call;
        self.export(asked, |lua| entry::luau_run(lua, ext, name, args, call))
    }

    /// The answer to a question that the extension asked, as its `event`.
    pub fn answered(
        &self,
        asked: impl Into<Asked>,
        ext: &Table,
        question: u64,
        choice: &str,
        how: AnsweredHow,
    ) -> villa::Result<()> {
        let asked = self.numbered(asked);
        let call = asked.call;
        let what = Outcome::Answered(Answer {
            question,
            choice: choice.to_string(),
            how,
        });
        self.export(asked, |lua| entry::luau_event(lua, ext, call, what))
    }

    /// What the state holds now, in bytes.
    pub fn used_memory(&self) -> usize {
        self.lua.used_memory()
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }
}

impl Drop for LuauHost {
    fn drop(&mut self) {
        self.unload();
    }
}
