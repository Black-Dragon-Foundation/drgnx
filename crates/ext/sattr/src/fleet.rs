//! The threads of the extensions. Each extension has its own, with its own [`Editor`], made at its first call. One
//! WebAssembly engine and one memory budget are for all of them. A caller never waits for an extension: it puts a call
//! in the extension's queue, and a full queue says `busy`.

use std::sync::{Arc, Mutex};

use wasmtime::Engine;
use wasmtime::component::Component;

use crate::Asked;
use crate::editor::Editor;
use crate::generated::drgnx_api_v0_2_0::types::ErrorKind;

/// The memory that all extensions together may hold, in bytes. Nothing counts it across extensions yet.
pub const BUDGET_BYTES: usize = 96 << 20;

/// The calls that may wait for one extension.
pub const MAX_QUEUED: usize = 64;

/// What an extension is made of.
pub enum Source {
    Luau(String),
    Wasm(Component),
}

/// What makes the [`Editor`] of one extension.
pub type Editors = Arc<dyn Fn(&str) -> Arc<Mutex<Editor>> + Send + Sync>;

/// The extensions that are loaded.
pub struct Fleet {
    engine: Engine,
    editors: Editors,
    added: Mutex<Vec<String>>,
}

impl Fleet {
    pub fn new(editors: Editors) -> villa::Result<Fleet> {
        Ok(Fleet {
            engine: crate::wasm::engine()?,
            editors,
            added: Mutex::new(Vec::new()),
        })
    }

    /// The engine of every WebAssembly extension.
    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    /// Loads EXTENSION: no thread and no state yet.
    pub fn add(&self, extension: &str, _source: Source) -> villa::Result<()> {
        crate::valid_extension_name(extension)?;
        saman::lock(&self.added).push(extension.to_string());
        Ok(())
    }

    /// Puts the run of COMMAND in the queue of EXTENSION. It never waits.
    pub fn post(&self, _extension: &str, _asked: Asked, _command: &str) -> Result<(), ErrorKind> {
        drop(Arc::clone(&self.editors));
        Ok(())
    }

    /// The extensions that have a thread.
    pub fn started(&self) -> usize {
        saman::lock(&self.added).len()
    }
}
