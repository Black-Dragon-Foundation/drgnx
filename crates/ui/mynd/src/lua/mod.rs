//! mynd::lua: the UI API in Luau (spec §5.2, docs/develop/ui.md "Luau").
//!
//! A Luau document is a plain function: a function given where a value is expected is a formula, a string or a number
//! is a static value, a table is a set of options. State tables and model objects are proxies: tables with a locked
//! metatable whose `__index` and `__len` record the read into the formula being run, and whose `__newindex` raises.
//! The binding is hand-written once here (closures and metatables are not WIT-shaped), and never as `UserData` (the
//! `no-hand-luau-binding` rule stands).
//!
//! - A write to state while a formula runs raises in place, and the formula keeps its old value.
//! - The interrupt stops a formula after 8 ms; the error is shown in place.
//! - Reloading a module rebuilds every instance; states survive by name. A load error keeps the old definitions.
//! - A Luau `ui.present` overrides the Rust presentation of its type while its module is loaded.

mod api;
mod fuzzy;
mod proxy;
pub(crate) mod types;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, mpsc};

use bod::CommandId;
use mlua::{Function, Table, Value};
use tafl::{AnyObj, Engine};

use self::api::{MAKE_UI, MAKE_UI_SRC, build, build_later};
use self::proxy::{Ctx, message};
use crate::host::Documents;
use crate::present::Entry;

/// Whose code a Luau state runs: one `mlua::Lua` per trust.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Trust {
    /// The shipped chrome.
    Builtin,
    /// The user's configuration and documents.
    User,
    /// One extension, sandboxed.
    Extension(u64),
}

/// What a module's run asked for (`ui.doc`, `ui.present`): applied only when the whole module ran.
enum Reg {
    Doc(String, Function),
    Present {
        ty: String,
        f: Function,
        default: Option<String>,
        menu: Vec<String>,
    },
}

/// A loaded module: the documents it defined, and for each type it presents, what that type had before it (restored
/// when it is unloaded).
#[derive(Default)]
struct Module {
    docs: Vec<String>,
    saved: HashMap<&'static str, Option<Entry>>,
}

/// One Luau state and the modules loaded into it.
pub struct Lua {
    ctx: Rc<Ctx>,
    trust: Trust,
    pending: Rc<RefCell<Vec<Reg>>>,
    modules: BTreeMap<PathBuf, Module>,
    errors: Vec<(PathBuf, String)>,
}

/// The modules' files: readable when one changed ([`Watch::changed`] says which).
pub struct Watch {
    wake: UnixStream,
    changed: mpsc::Receiver<PathBuf>,
    _watcher: Vec<eitri::watch::Watch>,
}

impl Watch {
    /// Readable when a watched file changed.
    pub fn fd(&self) -> std::os::fd::BorrowedFd<'_> {
        std::os::fd::AsFd::as_fd(&self.wake)
    }

    /// The files that changed since the last call (never waits).
    pub fn changed(&mut self) -> Vec<PathBuf> {
        let mut drain = [0u8; 64];
        while matches!((&self.wake).read(&mut drain), Ok(n) if n > 0) {}
        let mut out: Vec<PathBuf> = self.changed.try_iter().collect();
        out.sort();
        out.dedup();
        out
    }
}

fn lua_err(what: &str, e: &mlua::Error) -> villa::Error {
    villa::Error::internal(format!("{what}: {}", message(e)))
}

impl Lua {
    /// A new Luau state of trust T, with the `drgnx.ui` API, reading the types DOCS exposes.
    pub fn new(_e: &mut Engine, docs: &mut Documents, t: Trust) -> villa::Result<Lua> {
        let vm = mlua::Lua::new();
        let ctx =
            Ctx::new(vm.clone(), docs.types.clone()).map_err(|e| lua_err("The Luau state", &e))?;
        let pending: Rc<RefCell<Vec<Reg>>> = Rc::default();
        let module = Self::module(&vm, &pending).map_err(|e| lua_err("The Luau API", &e))?;
        let setup = || -> mlua::Result<()> {
            let make: Function = vm.load(MAKE_UI_SRC).set_name("drgnx.ui").into_function()?;
            vm.set_named_registry_value(MAKE_UI, make)?;
            let require = vm.create_function(move |_, name: String| match name.as_str() {
                "drgnx.ui" => Ok(module.clone()),
                other => Err(mlua::Error::runtime(format!(
                    "there is no module `{other}`"
                ))),
            })?;
            vm.globals().set("require", require)
        };
        setup().map_err(|e| lua_err("The Luau API", &e))?;
        Ok(Lua {
            ctx,
            trust: t,
            pending,
            modules: BTreeMap::new(),
            errors: Vec::new(),
        })
    }

    /// The `drgnx.ui` module: `ui.doc(name, f)` and `ui.present(type, f, { default = "cmd", "cmd2", … })`, kept for the
    /// running load to apply.
    fn module(vm: &mlua::Lua, pending: &Rc<RefCell<Vec<Reg>>>) -> mlua::Result<Table> {
        let m = vm.create_table()?;
        let p = pending.clone();
        m.set(
            "doc",
            vm.create_function(move |_, (name, f): (String, Function)| {
                p.borrow_mut().push(Reg::Doc(name, f));
                Ok(())
            })?,
        )?;
        let p = pending.clone();
        m.set(
            "present",
            vm.create_function(move |_, (ty, f, o): (String, Function, Option<Table>)| {
                let (mut default, mut menu) = (None, Vec::new());
                if let Some(o) = o {
                    default = o.get::<Option<String>>("default")?;
                    menu.extend(default.clone());
                    for c in o.sequence_values::<String>() {
                        menu.push(c?);
                    }
                }
                p.borrow_mut().push(Reg::Present {
                    ty,
                    f,
                    default,
                    menu,
                });
                Ok(())
            })?,
        )?;
        Ok(m)
    }

    /// Whose code this state runs.
    pub fn trust(&self) -> Trust {
        self.trust
    }

    /// How many model objects, lists and states the proxies of this state name now (a slot is freed when no proxy names
    /// it; the freeing runs when the proxies made double, after a full collection).
    pub fn live_handles(&self) -> usize {
        self.ctx.live_handles()
    }

    /// Frees the slots no proxy names, after a full collection (the test's way to ask what a sweep leaves).
    pub fn sweep_handles(&self) -> villa::Result<()> {
        self.ctx
            .sweep()
            .map_err(|e| lua_err("The proxies' sweep", &e))
    }

    /// The commands' titles by id: a control built with no name is named by its command's title.
    pub fn set_command_titles(&self, titles: std::collections::HashMap<String, String>) {
        self.ctx.set_titles(titles);
    }

    /// What went wrong in the builds of this state that could not raise it (an icon button with no name, a presentation
    /// that failed or ran past its budget), since the last call.
    pub fn take_problems(&self) -> Vec<String> {
        self.ctx.take_problems()
    }

    /// F with every build of this state held to LIMIT of CPU time: a build past it is stopped and noted as a problem
    /// ([`Lua::take_problems`]).
    pub fn bounded<T>(&self, limit: std::time::Duration, f: impl FnOnce() -> T) -> T {
        self.ctx.bounded(limit, f)
    }

    /// Run the module at PATH: its documents and presentations are registered. A module loaded again is a reload: every
    /// instance is rebuilt, its states kept by name. A load error keeps the old definitions, and is kept beside the
    /// source ([`Lua::errors`]).
    pub fn load(
        &mut self,
        b: &saman::Blocking,
        e: &mut Engine,
        docs: &mut Documents,
        path: &Path,
    ) -> villa::Result<()> {
        match eitri::read_string(b, path, MODULE_MAX) {
            Ok(src) => self.load_source(e, docs, path, &src),
            Err(err) => {
                let msg = err.to_string();
                self.errors.retain(|(p, _)| p != path);
                self.errors.push((path.to_path_buf(), msg.clone()));
                Err(villa::Error::invalid(format!(
                    "The module {} did not load: {msg}",
                    path.display()
                )))
            }
        }
    }

    /// Run the module NAME whose source is SRC (a module a program ships inside itself: its name is no file, and
    /// [`Lua::watch`] leaves it alone). The rules of [`Lua::load`] hold: a module loaded again is a reload, and a load
    /// error keeps the old definitions and is kept beside NAME.
    pub fn load_source(
        &mut self,
        e: &mut Engine,
        docs: &mut Documents,
        name: &Path,
        src: &str,
    ) -> villa::Result<()> {
        match self.run(name, src) {
            Ok(regs) => {
                self.errors.retain(|(p, _)| p != name);
                self.apply(e, docs, name, regs);
                Ok(())
            }
            Err(msg) => {
                self.errors.retain(|(p, _)| p != name);
                self.errors.push((name.to_path_buf(), msg.clone()));
                Err(villa::Error::invalid(format!(
                    "The module {} did not load: {msg}",
                    name.display()
                )))
            }
        }
    }

    /// Run the module at PATH from SRC: what it registers, or why it failed (nothing it asked for is applied then).
    fn run(&mut self, path: &Path, src: &str) -> Result<Vec<Reg>, String> {
        self.pending.borrow_mut().clear();
        let ran = self
            .ctx
            .vm
            .load(src)
            .set_name(path.display().to_string())
            .exec();
        let regs = std::mem::take(&mut *self.pending.borrow_mut());
        ran.map_err(|e| message(&e))?;
        let types = self.ctx.types.borrow();
        for r in &regs {
            if let Reg::Present { ty, .. } = r
                && types.get(ty).is_none()
            {
                return Err(format!(
                    "`ui.present(\"{ty}\")`: the type `{ty}` is not exposed"
                ));
            }
        }
        Ok(regs)
    }

    /// Apply module PATH's registrations REGS (its earlier ones go), and build every instance again.
    fn apply(&mut self, e: &mut Engine, docs: &mut Documents, path: &Path, regs: Vec<Reg>) {
        let prev = self.modules.remove(path).unwrap_or_default();
        let mut m = Module::default();
        for r in regs {
            match r {
                Reg::Doc(name, f) => {
                    let ctx = self.ctx.clone();
                    docs.register(&name, move |ui, args| {
                        let vals = args
                            .dyns()
                            .into_iter()
                            .map(|d| ctx.to_lua(d))
                            .collect::<mlua::Result<Vec<Value>>>()
                            .and_then(|vals| build(&ctx, ui, &f, vals));
                        vals.map_err(|e| villa::Error::invalid(message(&e)))
                    });
                    m.docs.push(name);
                }
                Reg::Present {
                    ty,
                    f,
                    default,
                    menu,
                } => {
                    let Some(t) = self.ctx.types.borrow().get(&ty) else {
                        continue;
                    };
                    let before = match prev.saved.get(t.name) {
                        Some(b) => b.clone(),
                        None => docs.pres.by_type.get(t.name).cloned(),
                    };
                    // what agents may not see stays so in another form too
                    let user_only = before.as_ref().is_some_and(|e| e.user_only);
                    m.saved.insert(t.name, before);
                    let ctx = self.ctx.clone();
                    let form = Rc::new(
                        move |ui: &mut crate::ui::Ui, o: AnyObj, _: crate::form::Form| match ctx
                            .obj(o)
                        {
                            Ok(p) => build_later(&ctx, ui, &f, vec![Value::Table(p)]),
                            Err(err) => tracing::warn!("a presentation's proxy: {}", message(&err)),
                        },
                    );
                    docs.pres.by_type.insert(
                        t.name,
                        Entry {
                            form,
                            menu: menu.iter().map(|c| CommandId::from(c.as_str())).collect(),
                            default: default.as_deref().map(CommandId::from),
                            user_only,
                        },
                    );
                }
            }
        }
        for name in prev.docs.iter().filter(|n| !m.docs.contains(n)) {
            docs.unregister(name);
        }
        for (ty, before) in prev.saved {
            if !m.saved.contains_key(ty) {
                restore(docs, ty, before);
            }
        }
        self.modules.insert(path.to_path_buf(), m);
        docs.rebuild_all(e);
    }

    /// Take the module at PATH out: what it overrode (a Rust presentation) is back, its documents are gone.
    pub fn unload(&mut self, e: &mut Engine, docs: &mut Documents, path: &Path) {
        let Some(m) = self.modules.remove(path) else {
            return;
        };
        for name in &m.docs {
            docs.unregister(name);
        }
        for (ty, before) in m.saved {
            restore(docs, ty, before);
        }
        self.errors.retain(|(p, _)| p != path);
        docs.rebuild_all(e);
    }

    /// Watch the loaded modules' files (notify, no polling).
    pub fn watch(&mut self, b: &saman::Blocking) -> villa::Result<Watch> {
        self.watch_dirs(b, &[], None)
    }

    /// Watch the loaded modules' files and the folders DIRS (a file made there later is reported too). With ONLY, a
    /// folder, a change is reported (and the wake socket written) only when its path is ONLY, inside it, or a folder on the
    /// way to it: DIRS may hold a folder above ONLY (it is not made yet), and what else happens there is not this
    /// watch's, so it never wakes its reader.
    pub fn watch_dirs(
        &mut self,
        b: &saman::Blocking,
        dirs: &[PathBuf],
        only: Option<&Path>,
    ) -> villa::Result<Watch> {
        let (wake, kick) = UnixStream::pair().map_err(|e| {
            villa::Error::io("The modules' watch could not be made.").with_source(e)
        })?;
        for end in [&wake, &kick] {
            end.set_nonblocking(true).map_err(|e| {
                villa::Error::io("The modules' watch could not be made.").with_source(e)
            })?;
        }
        let (tx, changed) = mpsc::channel();
        let only = only.map(Path::to_path_buf);
        let watched = dirs.to_vec();
        // one reader for every watch below: each is a subscriber of the process's one OS watch (`eitri::watch`)
        let heard = Arc::new(move |ev: eitri::watch::Event| {
            let p = ev.path;
            // with ONLY: the way to it is an entry of a watched folder, not the folder itself
            if let Some(o) = &only
                && (!(p.starts_with(o) || o.starts_with(&p)) || (p != *o && watched.contains(&p)))
            {
                return;
            }
            if tx.send(p).is_err() {
                return;
            }
            // a full pipe already wakes the reader
            (&kick).write_all(&[1]).unwrap_or_default();
        });
        let mut held = Vec::new();
        let mut watch_path = |p: &Path| {
            let heard = heard.clone();
            let spec = eitri::watch::Spec {
                path: p.to_path_buf(),
                kinds: eitri::watch::Kinds::CHANGES,
                recursive: false,
            };
            eitri::watch::watch_with(spec, move |ev| heard(ev))
                .map(|w| held.push(w))
                .map_err(|e| {
                    villa::Error::io(format!("{} could not be watched.", p.display()))
                        .with_source(e)
                })
        };
        // a module a program ships inside itself has no file to watch
        for p in self.modules.keys().filter(|p| eitri::fs::is_file(b, p)) {
            watch_path(p)?;
        }
        for d in dirs {
            watch_path(d)?;
        }
        Ok(Watch {
            wake,
            changed,
            _watcher: held,
        })
    }

    /// The module that defines document NAME (its file, or the name of a part a program ships inside itself).
    pub fn module_of_document(&self, name: &str) -> Option<&Path> {
        self.modules
            .iter()
            .find(|(_, m)| m.docs.iter().any(|d| d == name))
            .map(|(p, _)| p.as_path())
    }

    /// The module that presents type TY.
    pub fn module_of_type(&self, ty: &str) -> Option<&Path> {
        self.modules
            .iter()
            .find(|(_, m)| m.saved.contains_key(ty))
            .map(|(p, _)| p.as_path())
    }

    /// The load errors, each beside its module's path.
    pub fn errors(&self) -> &[(PathBuf, String)] {
        &self.errors
    }
}

/// The largest module file read (bytes).
const MODULE_MAX: u64 = 4 << 20;

/// Type TY's presentation is BEFORE again (none: it has none).
fn restore(docs: &mut Documents, ty: &'static str, before: Option<Entry>) {
    match before {
        Some(b) => {
            docs.pres.by_type.insert(ty, b);
        }
        None => {
            docs.pres.by_type.remove(ty);
        }
    }
}
