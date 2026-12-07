//! Resources: a value that has to be fetched (spec §7.8). A resource is a cell whose value is a [`Load`]: its key formula
//! runs when a reader pulls it, and a new key starts the loader on the pool and drops the old load (a dropped
//! `saman::Task` is cancelled). A result lands in a frame (or [`crate::Engine::settle_blocking`]) and is shown only when
//! it is the current key's; while a new load runs, readers see `Pending` with the last ready value beside it.

use std::any::Any;
use std::sync::Arc;

use crate::cell::{CellId, Formula, Stage, State, Value};
use crate::engine::Engine;
use crate::ops::pool::{self, Landing};
use crate::propagate::{DIRTY, FORMULA};
use crate::rd::{Rd, Wr};
use crate::slab::{Node, SlabId};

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
        self.attempt.update(w, |a| a.wrapping_add(1));
    }

    /// The resource's cell (a demand root).
    pub fn id(self) -> CellId {
        self.cell.id()
    }
}

impl Engine {
    /// A resource in slab S: KEY is a formula over other cells; LOADER starts a load of a key on the pool. Nothing loads
    /// until a reader pulls the resource.
    pub fn resource<K, T, KF, L>(&mut self, s: SlabId, key: KF, loader: L) -> Resource<T>
    where
        K: Value,
        T: Value + Send,
        KF: Fn(&Rd) -> K + 'static,
        L: Fn(K) -> saman::Task<villa::Result<T>> + 'static,
    {
        let attempt = self.state(s, 0u64);
        let slab = self.core.slab_idx(s);
        let node = ResourceNode {
            key,
            loader,
            attempt,
            value: None,
            current: None,
            generation: 0,
        };
        let cell = Formula::new(self.core.alloc(
            slab,
            Box::new(node),
            FORMULA | DIRTY,
            Stage::Formula as u8,
        ));
        Resource { cell, attempt }
    }
}

/// A resource's cell: its key and loader, what it shows, the load it shows (key and attempt) and that load's number.
struct ResourceNode<K, T, KF, L> {
    key: KF,
    loader: L,
    attempt: State<u64>,
    value: Option<Load<T>>,
    current: Option<(K, u64)>,
    generation: u64,
}

impl<K, T, KF, L> ResourceNode<K, T, KF, L>
where
    T: Value,
{
    /// Show V: true when it differs from what was shown.
    fn show(&mut self, v: Load<T>) -> bool {
        if self.value.as_ref() == Some(&v) {
            return false;
        }
        self.value = Some(v);
        true
    }
}

impl<K, T, KF, L> Node for ResourceNode<K, T, KF, L>
where
    K: Value,
    T: Value + Send,
    KF: Fn(&Rd) -> K + 'static,
    L: Fn(K) -> saman::Task<villa::Result<T>> + 'static,
{
    fn run(&mut self, r: &Rd) -> bool {
        let core = &r.e.core;
        let my = core.current();
        let want = ((self.key)(r), self.attempt.get(r));
        let landed = core.loads.borrow_mut().remove(&my);
        let same = self.current.as_ref() == Some(&want);
        if same {
            // the load shown, or still running: only its own result changes what is shown
            return match landed {
                Some((g, res)) if g == self.generation => {
                    match res.downcast::<villa::Result<T>>() {
                        Ok(res) => match *res {
                            Ok(v) => self.show(Load::Ready(v)),
                            Err(err) => self.show(Load::Failed(Arc::new(err))),
                        },
                        Err(_) => false,
                    }
                }
                _ => false,
            };
        }
        // a new key (or a retry): the old load is dropped (cancelled) and a new one starts
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let task = (self.loader)(want.0.clone());
        pool::push(
            r.e,
            my,
            Box::pin(async move {
                let res: villa::Result<T> = task.await.and_then(|res| res);
                Landing::Load {
                    generation,
                    res: Box::new(res),
                }
            }),
        );
        self.current = Some(want);
        let stale = match &self.value {
            Some(Load::Ready(v)) => Some(v.clone()),
            Some(Load::Pending(s)) => s.clone(),
            _ => None,
        };
        self.show(Load::Pending(stale))
    }
    fn value(&self) -> Option<&dyn Any> {
        self.value.as_ref().map(|v| v as &dyn Any)
    }
    fn value_mut(&mut self) -> Option<&mut dyn Any> {
        self.value.as_mut().map(|v| v as &mut dyn Any)
    }
    fn into_value(self: Box<Self>) -> Option<Box<dyn Any>> {
        self.value.map(|v| Box::new(v) as Box<dyn Any>)
    }
    fn bytes(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}
