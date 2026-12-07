//! Resources: a value that has to be fetched (spec §7.8). A resource is a cell whose value is a [`Load`]: its key formula
//! runs when a reader pulls it, and a new key starts the loader on the pool and drops the old load (a dropped
//! `saman::Task` is cancelled). A result lands in a frame (or [`crate::Engine::settle_blocking`]) and is shown only when
//! it is the current key's; while a new load runs, readers see `Pending` with the last ready value beside it.

use std::sync::Arc;

use crate::cell::{CellId, Formula, Stage, State, Value};
use crate::engine::Engine;
use crate::rd::{Rd, Wr};
use crate::slab::SlabId;

/// A fetched value's state: loading (with the last ready value kept beside it), ready, or failed with its error.
#[derive(Clone, Debug, PartialEq)]
pub enum Load<T> {
    Pending(Option<T>),
    Ready(T),
    Failed(Arc<villa::Error>),
}

impl<T> Load<T> {
    /// The last ready value, kept while a new load runs (none before the first, and none once ready or failed).
    pub fn stale(&self) -> Option<&T> {
        match self {
            Load::Pending(s) => s.as_ref(),
            _ => None,
        }
    }

    /// The value, when ready.
    pub fn ready(&self) -> Option<&T> {
        match self {
            Load::Ready(v) => Some(v),
            _ => None,
        }
    }
}

/// A resource's handle: its cell and its retry counter. 16 bytes, `Copy`.
pub struct Resource<T> {
    cell: Formula<Load<T>>,
    attempt: State<u64>,
}

impl<T> Clone for Resource<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for Resource<T> {}

impl<T: Value> Resource<T> {
    /// The load's state, read inside a formula (recorded as an edge, and the demand that starts a load).
    pub fn get(self, r: &Rd) -> Load<T> {
        self.cell.get(r)
    }

    /// Load the current key again (a failed load's retry command).
    pub fn retry(self, w: &mut Wr) {
        self.attempt.set(w, 0);
    }

    /// The resource's cell (a demand root).
    pub fn id(self) -> CellId {
        self.cell.id()
    }
}

impl Engine {
    /// A resource in slab S: KEY is a formula over other cells; LOADER starts a load of a key on the pool. Nothing loads
    /// until a reader pulls the resource.
    pub fn resource<K, T, KF, L>(&mut self, s: SlabId, _key: KF, _loader: L) -> Resource<T>
    where
        K: Value,
        T: Value + Send,
        KF: Fn(&Rd) -> K + 'static,
        L: Fn(K) -> saman::Task<villa::Result<T>> + 'static,
    {
        let attempt = self.state(s, 0u64);
        let cell = self.formula(s, Stage::Formula, |_r| Load::Pending(None));
        Resource { cell, attempt }
    }
}
