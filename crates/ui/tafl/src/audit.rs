//! The why-audit's read of the graph: what a cell read the last time it ran (`ui.why`). The edges are the ones that
//! propagate a change, so the answer is the graph that drew the pixel, never a second record of it.

use crate::cell::CellId;
use crate::engine::Engine;
use crate::model::{AnyObj, ModelRef};
use crate::propagate::{ALL, CLOCK, FORMULA, OBJECT};
use crate::splice::Key;

/// What a cell is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CellKind {
    /// A state cell.
    State,
    /// A formula.
    Formula,
    /// A clock cell.
    Clock,
    /// A model collection.
    List,
    /// A model object of the named type.
    Object(&'static str),
}

/// One source of a formula: a cell it read the last time it ran.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Upstream {
    pub cell: CellId,
    pub kind: CellKind,
    /// For an object: the names of the fields the formula read (every field for a read of the whole object).
    pub fields: Vec<&'static str>,
}

impl Engine {
    /// The model object with key K when it is alive and of type TY: an agent's reference (type and key) back to its
    /// object. A key of a freed cell, or of an object of another type, is none.
    pub fn object(&self, k: Key, ty: &str) -> Option<AnyObj> {
        let core = &self.core;
        let c = k.cell();
        if !core.is_live(c) {
            return None;
        }
        let g = core.g.borrow();
        let u = c.idx as usize;
        if g.flags[u] & OBJECT == 0 {
            return None;
        }
        let schema = g.node[u].as_ref()?.schema()?;
        (schema.name == ty)
            .then(|| AnyObj::new(ModelRef { cell: c, aux: 0 }, schema.name, (schema.of)()))
    }

    /// The sources cell C read the last time it ran, in the order it read them (none for a state, or a formula that
    /// never ran: pull it first). A cell that is gone has none.
    pub fn sources(&self, c: CellId) -> Vec<Upstream> {
        let core = &self.core;
        if !core.is_live(c) {
            return Vec::new();
        }
        let g = core.g.borrow();
        let mut out = Vec::new();
        for &s in g.src.of(c.idx) {
            let u = s as usize;
            let node = g.node[u].as_ref();
            let flags = g.flags[u];
            let schema = node.and_then(|n| n.schema());
            let kind = if flags & OBJECT != 0 {
                CellKind::Object(schema.map_or("?", |s| s.name))
            } else if flags & CLOCK != 0 {
                CellKind::Clock
            } else if flags & FORMULA != 0 {
                CellKind::Formula
            } else if node.is_some_and(|n| n.list_row().is_some()) {
                CellKind::List
            } else {
                CellKind::State
            };
            let fields = match (flags & OBJECT != 0, schema) {
                (true, Some(sc)) => {
                    let mask = g.masks.get(&(s, c.idx)).copied().unwrap_or(ALL);
                    sc.fields
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| mask & (1u64 << i) != 0)
                        .map(|(_, f)| f.name)
                        .collect()
                }
                _ => Vec::new(),
            };
            out.push(Upstream {
                cell: CellId {
                    idx: s,
                    round: g.round[u],
                },
                kind,
                fields,
            });
        }
        out
    }
}
