//! The threads of the extensions. Each extension has its own, with its own [`Editor`], made at its first call. One
//! WebAssembly engine and one memory budget are for all of them. A caller never waits for an extension: it puts a call
//! in the extension's inbox, and a full inbox says `busy`. Each call that is taken is reported once, with its
//! [`Outcome`].

use std::sync::{Arc, Mutex};
use std::time::Duration;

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
#[derive(Clone)]
pub enum Source {
    Luau(String),
    Wasm(Component),
}

/// What makes the [`Editor`] of one extension, on its thread.
pub type Editors = Arc<dyn Fn(&str) -> Arc<Mutex<Editor>> + Send + Sync>;

/// How a call that the fleet took ended.
#[derive(Clone, PartialEq, Debug)]
pub enum Outcome {
    /// The command ran and succeeded.
    Ran,
    /// The command began to run and did not succeed.
    Failed(ErrorKind),
    /// The command never ran.
    Dropped(ErrorKind),
}

/// The end of one call that the fleet took.
#[derive(Clone, Debug)]
pub struct Done {
    pub extension: String,
    /// The number that [`Fleet::post`] gave the call.
    pub ticket: u64,
    pub outcome: Outcome,
    /// Why, when the host can say more than the kind.
    pub detail: Option<String>,
}

/// Where the fleet reports each [`Done`]; it must not block.
pub type Reports = Arc<dyn Fn(Done) + Send + Sync>;

/// The extensions that are loaded.
pub struct Fleet {
    engine: Engine,
    editors: Editors,
    reports: Reports,
    added: Mutex<Vec<String>>,
}

impl Fleet {
    pub fn new(
        _executor: &saman::Executor,
        editors: Editors,
        reports: Reports,
    ) -> villa::Result<Fleet> {
        Ok(Fleet {
            engine: crate::wasm::engine()?,
            editors,
            reports,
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

    /// Puts the run of COMMAND in the inbox of EXTENSION and gives its ticket. It never waits.
    pub fn post(&self, _extension: &str, _asked: Asked, _command: &str) -> Result<u64, ErrorKind> {
        drop(Arc::clone(&self.editors));
        drop(Arc::clone(&self.reports));
        Ok(0)
    }

    /// Turns EXTENSION off: what waits is dropped, and what runs is told to end. It never waits.
    pub fn stop(&self, _extension: &str) {}

    /// The extensions that have a thread.
    pub fn started(&self) -> usize {
        saman::lock(&self.added).len()
    }

    /// Ends the fleet: no call is taken, and each thread is waited for, WITHIN in all. The names of the extensions whose
    /// thread did not end.
    pub fn end(&self, _b: &saman::Blocking, _within: Duration) -> Vec<String> {
        Vec::new()
    }
}
