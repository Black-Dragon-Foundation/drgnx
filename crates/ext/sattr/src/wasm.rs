//! The component host: wasmtime's bindings for the world, the store's state, and an engine that meters every call by
//! fuel and by epoch, with a limit on memory and on tables. Every function binding is generated; an import that the
//! guest makes lands in the editor's `Api` through `WasmApi`, with the caller.
//!
//! A guest is run only through [`Guest`], whose every call arms fuel and the epoch, says for whom the call is, and puts
//! the origin back afterwards, as `LuauHost` does. The raw pieces are private.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use bod::Origin;
use wasmtime::component::{Component, Linker};
use wasmtime::{Config, Engine, ResourceLimiter, Store};

use crate::generated::drgnx_api_v0_2_0::entry::{Answer, AnsweredHow, Outcome};
use crate::generated::drgnx_api_v0_2_0::exports::entry;
use crate::generated::drgnx_api_v0_2_0::types::Error;
use crate::generated::rt::HandleTable;
use crate::generated::{Api, WasmApi};
use crate::{Asked, Caller, Limits, Stop};

pub mod bindings {
    wasmtime::component::bindgen!({
        path: "../mal",
        world: "extension",
        imports: { default: trappable },
    });
}

/// What a store holds: the API the guest's imports reach, and what it may use.
pub struct State<A> {
    pub(crate) api: WasmApi<A>,
    memory_bytes: usize,
    table_elements: usize,
    denied: u32,
}

impl<A> State<A> {
    fn enter(&self, asked: Asked) -> Asked {
        let mut c = match self.api.1.write() {
            Ok(c) => c,
            Err(p) => p.into_inner(),
        };
        c.enter(asked)
    }

    fn origin(&self) -> Origin {
        match self.api.1.read() {
            Ok(c) => c.origin.clone(),
            Err(p) => p.into_inner().origin.clone(),
        }
    }
}

impl<A: Send> ResourceLimiter for State<A> {
    fn memory_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if desired > self.memory_bytes {
            self.denied += 1;
            return Ok(false);
        }
        Ok(true)
    }

    fn table_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if desired > self.table_elements {
            self.denied += 1;
            return Ok(false);
        }
        Ok(true)
    }
}

/// An engine that meters every call by fuel and by epoch.
pub fn engine() -> villa::Result<Engine> {
    let mut c = Config::new();
    c.consume_fuel(true).epoch_interruption(true);
    Engine::new(&c).map_err(|e| {
        villa::Error::internal("The extension engine could not start.")
            .with_detail(format!("{e:#}"))
    })
}

/// A linker with every interface of the world linked to A.
pub fn linker<A: Api + Send + 'static>(engine: &Engine) -> villa::Result<Linker<State<A>>> {
    let mut linker = Linker::new(engine);
    crate::generated::wasm_link::<A>(&mut linker).map_err(|e| {
        villa::Error::internal("The extension API could not be linked.")
            .with_detail(format!("{e:#}"))
    })?;
    Ok(linker)
}

/// The epoch's clock: one tick a millisecond, but only while a guest runs a call ([`EpochClock::calling`]); an idle guest
/// costs no wakeup. The guests hold it, so a deadline is never armed without a clock to reach it.
#[derive(Clone)]
pub struct EpochClock {
    pool: saman::Handle,
    engine: Engine,
    /// How many calls run now.
    calls: Arc<AtomicUsize>,
}

/// A running call's ticks: the epoch ticks until it is dropped.
pub struct CallTicks {
    calls: Arc<AtomicUsize>,
    _task: saman::Task<()>,
}

impl Drop for CallTicks {
    fn drop(&mut self) {
        self.calls.fetch_sub(1, Ordering::AcqRel);
    }
}

impl EpochClock {
    /// Whether a guest's call is running now, so the epoch is ticking.
    pub fn ticking(&self) -> bool {
        self.calls.load(Ordering::Acquire) > 0
    }

    /// The ticks of one call: hold the result for as long as the guest runs.
    pub fn calling(&self) -> CallTicks {
        self.calls.fetch_add(1, Ordering::AcqRel);
        let engine = self.engine.clone();
        CallTicks {
            calls: Arc::clone(&self.calls),
            _task: self.pool.spawn("epoch-ticker", async move {
                for _ in 0..u64::MAX {
                    stund::sleep(Duration::from_millis(1)).await;
                    engine.increment_epoch();
                }
            }),
        }
    }
}

/// Make the epoch's clock for ENGINE on EXECUTOR: it ticks only while a call holds [`EpochClock::calling`].
pub fn ticker(executor: &saman::Executor, engine: Engine) -> EpochClock {
    EpochClock {
        pool: executor.handle(),
        engine,
        calls: Arc::new(AtomicUsize::new(0)),
    }
}

/// One extension's component, instantiated: its store holds the caller and the limits.
pub struct Guest<A: Send + 'static> {
    store: Store<State<A>>,
    ext: bindings::Extension,
    limits: Limits,
    stop: Stop,
    /// The number of the last call that the host gave one.
    calls: u64,
    /// the epoch's clock: held for as long as the guest lives, ticking only while one of its calls runs
    clock: EpochClock,
    /// the extension's resource handles, held to `limits.handles`
    handles: Arc<Mutex<HandleTable>>,
    /// drops every handle and tells the editor (see [`Guest::unload`])
    unload: Box<dyn Fn() -> usize + Send>,
}

fn guest_error(what: &str, e: wasmtime::Error) -> villa::Error {
    villa::Error::invalid(format!("{what} failed.")).with_detail(format!("{e:#}"))
}

impl<A: Api + Send + 'static> Guest<A> {
    /// Instantiate COMPONENT for EXTENSION (whose name must be valid), held to LIMITS.
    pub fn instantiate(
        engine: &Engine,
        linker: &Linker<State<A>>,
        component: &Component,
        api: &Arc<Mutex<A>>,
        extension: &str,
        limits: Limits,
        clock: &EpochClock,
    ) -> villa::Result<Self> {
        crate::valid_extension_name(extension)?;
        let caller = Arc::new(RwLock::new(Caller {
            extension: extension.to_string(),
            origin: Origin::Extension(extension.to_string()),
            host: crate::HostKind::Wasm,
            place: None,
            call: 0,
            via: Vec::new(),
        }));
        let handles = Arc::new(Mutex::new(HandleTable::new(limits.handles)));
        let unload = {
            let (api, caller, handles) =
                (Arc::clone(api), Arc::clone(&caller), Arc::clone(&handles));
            Box::new(move || crate::generated::drain_handles(&api, &caller, &handles))
        };
        let mut store = Store::new(
            engine,
            State {
                api: WasmApi(
                    Arc::clone(api),
                    caller,
                    limits.max_list,
                    Arc::clone(&handles),
                ),
                memory_bytes: limits.memory_bytes,
                table_elements: limits.table_elements,
                denied: 0,
            },
        );
        store.limiter(|s| s);
        // the instantiation itself runs the guest's start code: armed like any call
        arm(&mut store, &limits)?;
        let ticks = clock.calling();
        let ext = bindings::Extension::instantiate(&mut store, component, linker)
            .map_err(|e| guest_error("Instantiating the extension", e))?;
        drop(ticks);
        Ok(Guest {
            store,
            ext,
            limits,
            stop: Stop::default(),
            calls: 0,
            clock: clock.clone(),
            handles,
            unload,
        })
    }

    /// Unload the extension: every resource handle it still holds is dropped and the editor is told once of each. How
    /// many. Done when the guest is dropped too; a second call finds nothing.
    pub fn unload(&self) -> usize {
        (self.unload)()
    }

    /// The extension's table of resource handles.
    pub fn handles(&self) -> &Arc<Mutex<HandleTable>> {
        &self.handles
    }

    /// The flag that ends this extension.
    pub fn stop_flag(&self) -> Stop {
        self.stop.clone()
    }

    /// ASKED with a number: its own, or the next one.
    fn numbered(&mut self, asked: impl Into<Asked>) -> Asked {
        let mut asked = asked.into();
        if asked.call == 0 {
            self.calls += 1;
            asked.call = self.calls;
        }
        asked
    }

    /// F, the guest's call, armed with fuel and the epoch, as ASKED; the caller is put back whatever F does.
    fn call<T>(
        &mut self,
        asked: Asked,
        f: impl FnOnce(&mut Store<State<A>>, &bindings::Extension) -> wasmtime::Result<T>,
    ) -> villa::Result<T> {
        arm(&mut self.store, &self.limits)?;
        let before = self.store.data().enter(asked);
        let ticks = self.clock.calling();
        let r = f(&mut self.store, &self.ext);
        drop(ticks);
        self.store.data().enter(before);
        r.map_err(|e| guest_error("The extension's call", e))
    }

    /// The extension's `init`.
    pub fn init(&mut self, asked: impl Into<Asked>) -> villa::Result<()> {
        let asked = self.numbered(asked);
        self.call(asked, |s, e| entry::wasm_init(s, e))
    }

    /// The extension's `run` of the command NAME, with ARGS (JSON text), at the place of ASKED.
    pub fn run(
        &mut self,
        asked: impl Into<Asked>,
        name: &str,
        args: &str,
    ) -> villa::Result<Result<(), Error>> {
        let asked = self.numbered(asked);
        let call = asked.call;
        self.call(asked, |s, e| entry::wasm_run(s, e, name, args, call))
    }

    /// The answer to a question that the extension asked, as its `event`.
    pub fn answered(
        &mut self,
        asked: impl Into<Asked>,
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
        self.call(asked, |s, e| entry::wasm_event(s, e, call, what))
    }

    /// For whom the guest's calls into the API are, between calls: always the extension itself.
    pub fn origin(&self) -> Origin {
        self.store.data().origin()
    }

    /// How many times a limit said no to a memory or table growth.
    pub fn denied_growths(&self) -> u32 {
        self.store.data().denied
    }
}

impl<A: Send + 'static> Drop for Guest<A> {
    fn drop(&mut self) {
        (self.unload)();
    }
}

/// Renew the fuel and the epoch deadline: before each call into the guest.
fn arm<A: Send>(store: &mut Store<State<A>>, limits: &Limits) -> villa::Result<()> {
    let fail = |e: wasmtime::Error| {
        villa::Error::internal("The extension's limits could not be set.")
            .with_detail(format!("{e:#}"))
    };
    store.set_fuel(limits.steps).map_err(fail)?;
    store.set_epoch_deadline(limits.ticks);
    Ok(())
}
