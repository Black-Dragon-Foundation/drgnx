//! mynd::lua: the UI API in Luau (spec §5.2, docs/develop/documents.md "Luau").
//!
//! A Luau document is a plain function: a function given where a value is expected is a formula, a string or a number
//! is a static value, a table is a set of options. State tables and model objects are proxies: tables with a locked
//! metatable whose `__index` and `__len` record the read into the formula being run, and whose `__newindex` on a state
//! is a write. The binding is hand-written once here (closures and metatables are not WIT-shaped), and never as
//! `UserData` (the `no-hand-luau-binding` rule stands).
//!
//! - A write to state while a formula runs raises in place, and the formula keeps its old value.
//! - The interrupt stops a formula after 8 ms; the error is shown in place.
//! - Reloading a module rebuilds every instance of what it defines; states survive by name.
//! - A Luau `ui.present` overrides the Rust presentation of its type while its module is loaded.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use tafl::Engine;

use crate::host::Documents;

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

/// A loaded module: what it defined.
struct Module;

/// One Luau state and the modules loaded into it.
pub struct Lua {
    vm: mlua::Lua,
    trust: Trust,
    modules: BTreeMap<PathBuf, Module>,
    errors: Vec<(PathBuf, String)>,
}

/// The modules' files: readable when one changed ([`Watch::changed`] says which).
pub struct Watch {
    wake: std::os::unix::net::UnixStream,
    _watcher: Option<notify::RecommendedWatcher>,
}

impl Watch {
    /// Readable when a watched file changed.
    pub fn fd(&self) -> std::os::fd::BorrowedFd<'_> {
        std::os::fd::AsFd::as_fd(&self.wake)
    }

    /// The files that changed since the last call (never waits).
    pub fn changed(&mut self) -> Vec<PathBuf> {
        Vec::new()
    }
}

impl Lua {
    /// A new Luau state of trust T, with the `drgnx.ui` API.
    pub fn new(_e: &mut Engine, _docs: &mut Documents, t: Trust) -> villa::Result<Lua> {
        Ok(Lua {
            vm: mlua::Lua::new(),
            trust: t,
            modules: BTreeMap::new(),
            errors: Vec::new(),
        })
    }

    /// Run the module at PATH: its documents and presentations are registered. A module loaded again is a reload: every
    /// instance of what it defines is rebuilt, its states kept by name. A load error keeps the old definitions, and is
    /// kept beside the source ([`Lua::errors`]).
    pub fn load(
        &mut self,
        _e: &mut Engine,
        _docs: &mut Documents,
        path: &Path,
    ) -> villa::Result<()> {
        let _stub = (&self.vm, self.trust, &mut self.modules);
        Err(villa::Error::internal(format!(
            "stub: {} is not loaded",
            path.display()
        )))
    }

    /// Take the module at PATH out: what it overrode (a Rust presentation) is back, its documents are gone.
    pub fn unload(&mut self, _e: &mut Engine, _docs: &mut Documents, _path: &Path) {}

    /// Watch the loaded modules' files (notify, no polling).
    pub fn watch(&mut self) -> villa::Result<Watch> {
        Err(villa::Error::internal("stub"))
    }

    /// The load errors, each beside its module's path.
    pub fn errors(&self) -> &[(PathBuf, String)] {
        &self.errors
    }
}
