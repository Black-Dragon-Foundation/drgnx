//! A block's value: static, or a formula cell. Content takes a formula (`ui.text(move |r| …)`): Rust infers a closure's
//! argument only from an `Fn` bound, never through a trait over closures and values, so static text has its own call
//! (`ui.label("…")`) and modifiers take plain values.

use tafl::{CellId, Engine, Formula, Rd, Value};

/// A static value, or a formula cell's.
#[derive(Clone)]
pub enum Val<T> {
    Static(T),
    Cell(Formula<T>),
}

impl<T: Value> Val<T> {
    /// The value, read inside a formula (a cell's read is recorded).
    pub fn read(&self, r: &Rd) -> T {
        match self {
            Val::Static(v) => v.clone(),
            Val::Cell(f) => f.get(r),
        }
    }

    /// The value now, outside a formula (a cell is brought up to date first).
    pub fn pull(&self, e: &mut Engine) -> T {
        match self {
            Val::Static(v) => v.clone(),
            Val::Cell(f) => e.pull(*f),
        }
    }

    /// The formula's cell, when it is one.
    pub fn cell(&self) -> Option<CellId> {
        match self {
            Val::Static(_) => None,
            Val::Cell(f) => Some(f.id()),
        }
    }
}

/// An icon of the look's set (Lucide), by name: `"file"`, `"folder"`, `"x"`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Icon(pub &'static str);
