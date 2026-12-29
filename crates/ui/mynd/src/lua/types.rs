//! The types readable by name: for each exposed model type, what reads a field by its name, what matches a collection
//! of it natively (`ui.match`) and what filters it by a function (`ui.filter`); an alignment's pairs (`ui.split`) and a
//! decoration's ranges (`ui.view`'s `decorate`). One table per `Documents`, shared with its Luau states;
//! `Documents::expose`, `expose_pairs` and `expose_ranged` are its only writers.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use tafl::{AnyList, AnyObj, Dyn, Engine, Model, ModelRef, Monotone, Rd, Schema};

use super::fuzzy;
use crate::spatial::Pair;
use crate::view::{RangeFn, Ranged, range_fn};

/// What reads field NAME of the object at O; `None` when the type has no such field.
pub(crate) type ReadFn = fn(&Rd, ModelRef, &str) -> Option<Dyn>;
/// What gives the items of L whose field FIELD matches the query KEY reads (fuzzy, case-insensitive), natively. With
/// ORDER (a text field that holds each item's place), a match at the start of FIELD comes first, then the place.
pub(crate) type MatchFn = fn(&mut Engine, AnyList, u32, Option<u32>, Query) -> Option<AnyList>;
/// What gives the items of L for which F holds.
pub(crate) type FilterFn = fn(&mut Engine, AnyList, Pred) -> Option<AnyList>;
/// A match's query, read from cells.
pub(crate) type Query = Box<dyn Fn(&Rd) -> Arc<str>>;
/// A filter's predicate over an object.
pub(crate) type Pred = Box<dyn Fn(AnyObj, &Rd) -> bool>;

/// An exposed type.
#[derive(Clone, Copy)]
pub(crate) struct Ty {
    /// The type's name (`"File"`), the presentation table's key.
    pub name: &'static str,
    pub read: ReadFn,
    pub matches: MatchFn,
    pub filter: FilterFn,
    /// Field NAME's index in the type's schema.
    pub field: fn(&str) -> Option<u32>,
    /// The type's schema (the override stub names its fields).
    pub schema: fn() -> &'static Schema,
}

/// What reads an alignment item's pair (`Pair`) when its type is known by name.
pub(crate) type PairFn = fn(AnyObj, &Rd) -> Option<(f32, f32)>;

/// The exposed types by name, and the pair and range readers of those that are alignments or decorations.
#[derive(Default)]
pub(crate) struct Types {
    by_name: HashMap<&'static str, Ty>,
    pairs: HashMap<&'static str, PairFn>,
    ranges: HashMap<&'static str, RangeFn>,
}

impl Types {
    pub fn expose<T: Model + Send + Sync>(&mut self) {
        self.by_name.insert(
            T::TYPE,
            Ty {
                name: T::TYPE,
                read: |r, o, name| r.read_dyn::<T>(o, name),
                matches: match_of::<T>,
                filter: filter_of::<T>,
                field: |name| {
                    let i = T::schema().fields.iter().position(|f| f.name == name)?;
                    u32::try_from(i).ok()
                },
                schema: T::schema,
            },
        );
    }

    pub fn get(&self, name: &str) -> Option<Ty> {
        self.by_name.get(name).copied()
    }

    /// T is exposed, and its objects are a split's alignment pairs.
    pub fn expose_pairs<T: Pair + Send + Sync>(&mut self) {
        self.expose::<T>();
        self.pairs.insert(T::TYPE, |o, r| {
            let (a, b) = T::pair(o.downcast::<T>()?, r);
            Some((a.0, b.0))
        });
    }

    /// T is exposed, and its objects are a decoration's ranges.
    pub fn expose_ranged<T: Ranged + Send + Sync>(&mut self) {
        self.expose::<T>();
        self.ranges.insert(T::TYPE, range_fn::<T>());
    }

    /// The pair reader of type NAME, when it is an alignment's.
    pub fn pair(&self, name: &str) -> Option<PairFn> {
        self.pairs.get(name).copied()
    }

    /// The range reader of type NAME, when it is a decoration's.
    pub fn range(&self, name: &str) -> Option<RangeFn> {
        self.ranges.get(name).copied()
    }
}

/// Field K.0 of V matches query K.1.
fn pred<T: Model>(v: &T, k: &(u32, Arc<str>)) -> bool {
    T::field_dyn(v, k.0)
        .as_text()
        .is_some_and(|t| fuzzy::matches(&t, &k.1))
}

/// A longer query on the same field only narrows the matches: the old result is filtered, not the whole list.
fn refines(old: &(u32, Arc<str>), new: &(u32, Arc<str>)) -> bool {
    old.0 == new.0 && new.1.starts_with(&*old.1)
}

fn match_of<T: Model + Send + Sync>(
    e: &mut Engine,
    l: AnyList,
    field: u32,
    order: Option<u32>,
    key: Query,
) -> Option<AnyList> {
    let l = l.downcast::<T>()?;
    let key = Rc::new(key);
    let query = key.clone();
    let mut out = l.filter_by(
        e,
        move |r| (field, query(r)),
        pred::<T>,
        Monotone::Yes(refines),
    );
    if let Some(order) = order {
        out = out.sort_by_with(
            e,
            move |r| key(r).to_lowercase(),
            move |o, r, query| {
                let v = o.get(r);
                let text = |i| {
                    T::field_dyn(&v, i)
                        .as_text()
                        .map(|t| t.to_string())
                        .unwrap_or_default()
                };
                let later = !text(field).to_lowercase().starts_with(query.as_str());
                (later, text(order))
            },
        );
    }
    Some(out.erase())
}

fn filter_of<T: Model>(e: &mut Engine, l: AnyList, f: Pred) -> Option<AnyList> {
    let l = l.downcast::<T>()?;
    Some(l.filter(e, move |o, r| f(o.erase(), r)).erase())
}
