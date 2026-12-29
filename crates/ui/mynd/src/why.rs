//! The why-audit (`ui.why`, spec 9.9): the chain of cells from a block to the state and the model fields it read. The
//! chain is the graph that drew the block (`tafl::Engine::sources`), read when it is asked for: there is no second
//! record of what a block read.

use std::collections::HashSet;
use std::fmt;

use kvardi::Lp;
use tafl::{CellId, CellKind, Engine};

use crate::block::{BlockId, Kind};
use crate::host::Documents;
use crate::value::Val;

/// How deep the chain goes (a formula over formulas over formulas stops here).
const DEPTH_MAX: usize = 16;

/// One cell of a chain.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct WhyLine {
    /// How far from the block: 0 is the block's own cell.
    pub depth: usize,
    /// What the cell is: `text`, `formula`, `state`, `list`, `clock`, or `File.name` for a model field.
    pub what: String,
}

/// Why a block shows what it shows.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Why {
    pub block: BlockId,
    /// The block's kind (`text`, `icon`, …).
    pub kind: &'static str,
    /// The chain, each cell before the cells it read.
    pub lines: Vec<WhyLine>,
}

impl Why {
    /// Whether the chain reads the model field `TY.FIELD` (`File.name`).
    pub fn reads(&self, field: &str) -> bool {
        self.lines.iter().any(|l| l.what == field)
    }
}

impl fmt::Display for Why {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.kind)?;
        if self.lines.is_empty() {
            return write!(f, ": no cell (a fixed value)");
        }
        for l in &self.lines {
            write!(f, "\n{}{}", "  ".repeat(l.depth + 1), l.what)?;
        }
        Ok(())
    }
}

impl Documents {
    /// Why block B shows what it shows: its own cells, each with the cells it read, back to the state and the model
    /// fields. A block of fixed values has an empty chain; a block that is gone has none.
    pub fn why(&self, e: &mut Engine, b: BlockId) -> Option<Why> {
        let node = self.tree.get(b)?;
        let roots = self.cells_of(e, &node.kind);
        let mut lines = Vec::new();
        let mut seen = HashSet::new();
        for (name, c) in roots {
            walk(e, name, c, 0, &mut seen, &mut lines);
        }
        Some(Why {
            block: b,
            kind: node.kind.name(),
            lines,
        })
    }

    /// Why the pixel at AT in window WINDOW shows what it shows: the chain of the innermost block there.
    pub fn why_at(&self, e: &mut Engine, window: u64, at: (Lp, Lp)) -> Option<Why> {
        let hit = self.hit(window, at)?;
        self.why(e, *hit.blocks.first()?)
    }

    /// The cells block KIND computes its look from, each with its role's name, brought up to date (a formula that never
    /// ran has no sources to show).
    fn cells_of(&self, e: &mut Engine, kind: &Kind) -> Vec<(&'static str, CellId)> {
        match kind {
            Kind::Text {
                v: Val::Cell(f), ..
            } => {
                warm(e, *f);
                vec![("text", f.id())]
            }
            Kind::Icon(Val::Cell(f)) => {
                warm(e, *f);
                vec![("icon", f.id())]
            }
            Kind::Input { state } => vec![("value", state.id())],
            Kind::Branch { key, .. } => {
                warm(e, *key);
                vec![("branch", key.id())]
            }
            Kind::Each { rows, view, .. } => {
                warm(e, *rows);
                vec![("rows", rows.id()), ("window", view.id())]
            }
            Kind::Split { pairs } => {
                warm(e, *pairs);
                vec![("anchors", pairs.id())]
            }
            Kind::Place { at } => {
                warm(e, *at);
                vec![("position", at.id())]
            }
            Kind::Canvas { draw, .. } => {
                warm(e, *draw);
                vec![("shapes", draw.id())]
            }
            _ => Vec::new(),
        }
    }
}

/// Formula F brought up to date. A formula that failed keeps its last sources, and the block shows its error in place.
fn warm<T: tafl::Value>(e: &mut Engine, f: tafl::Formula<T>) {
    if let Err(err) = e.try_pull(f) {
        tracing::debug!("the why-audit read a formula that failed: {}", err.message);
    }
}

/// Cell C (named NAME at depth DEPTH) and, below it, what it read.
fn walk(
    e: &Engine,
    name: &str,
    c: CellId,
    depth: usize,
    seen: &mut HashSet<CellId>,
    out: &mut Vec<WhyLine>,
) {
    out.push(WhyLine {
        depth,
        what: name.to_string(),
    });
    if depth >= DEPTH_MAX || !seen.insert(c) {
        return;
    }
    for up in e.sources(c) {
        match up.kind {
            CellKind::Object(ty) => {
                for f in &up.fields {
                    out.push(WhyLine {
                        depth: depth + 1,
                        what: format!("{ty}.{f}"),
                    });
                }
            }
            CellKind::Formula => walk(e, "formula", up.cell, depth + 1, seen, out),
            CellKind::State => out.push(WhyLine {
                depth: depth + 1,
                what: "state".to_string(),
            }),
            CellKind::List => out.push(WhyLine {
                depth: depth + 1,
                what: "list".to_string(),
            }),
            CellKind::Clock => out.push(WhyLine {
                depth: depth + 1,
                what: "clock".to_string(),
            }),
        }
    }
}
