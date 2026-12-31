//! The heap graph (docs/develop/debugging.md, spec §19.7 D7): `debug/heap` reads the objects reachable from an
//! expression, or from a frame's locals, at the current stop as cards and edges laid out in cells, and reads an open graph again at a later stop
//! with what changed; `debug/heap/close` forgets it. Event `debug-heap`: an open graph read again at a new stop of
//! its session (a `DebugHeapGraph`), sent to the editor that opened it.  The user's (the values are the program's).

use super::{invalid, method};
use crate::registry::Method;
use crate::wire::Error;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The longest expression or id, in bytes.
pub const TEXT_MAX: usize = 4096;
/// The most objects one graph holds.
pub const HEAP_NODES_MAX: u32 = 200;
/// The deepest one graph goes.
pub const HEAP_DEPTH_MAX: u32 = 32;

/// `debug/heap`: the graph of EXPR (a variable's `evaluateName`) in SESSION's FRAME (the selected one when none), at
/// most LIMIT objects (default 50) and DEPTH levels (default 8); with LOCALS, or a FRAME and no EXPR, the graph of
/// that frame's locals, whose first object is the frame (id `frame`, type `frame`, path `Locals`) with the locals as
/// its fields; or, with GRAPH, that open graph read again at the session's current stop.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct DebugHeap {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locals: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth: Option<u32>,
}

/// A field of an object: its NAME and VALUE text, and the object it refers to (TO).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct HeapField {
    pub name: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// A reference the walk left (the limit, the depth or the time): the objects behind it not shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cut: Option<u32>,
}

/// An object: its ID (the adapter's identity, or its path), TYPE, the PATH that reached it first, its FIELDS.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[schemars(transform = crate::cap::lists_1000)]
pub struct HeapNode {
    pub id: String,
    #[serde(rename = "type")]
    pub ty: String,
    pub path: String,
    pub fields: Vec<HeapField>,
}

/// An object's card: COL, ROW, WIDTH and HEIGHT in cells.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct HeapCard {
    pub id: String,
    pub col: u32,
    pub row: u32,
    pub width: u32,
    pub height: u32,
}

/// A reference: from field FIELD's row of card FROM into card TO's top row, through POINTS ([col, row] cells,
/// straight runs).  A CUT one (drawn dashed) has no TO: it ends at the stub of its FROM and FIELD.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[schemars(transform = crate::cap::lists_256)]
pub struct HeapEdge {
    pub from: String,
    pub field: u32,
    pub to: String,
    pub points: Vec<[u32; 2]>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cut: bool,
}

/// A cut field's stub, "+COUNT not shown": card FROM's field FIELD, one row at COL, ROW, WIDTH cells wide.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct HeapCut {
    pub from: String,
    pub field: u32,
    pub count: u32,
    pub col: u32,
    pub row: u32,
    pub width: u32,
}

/// `debug/heap`'s answer: the GRAPH's id; EXPR, or LOCALS for a frame's locals; the root's NODE (none: a scalar); the objects, CUT (references left at the
/// limit, the depth or the time), the layout (CARDS, EDGES, the cut fields' stubs CUTS, WIDTH × HEIGHT cells); against the graph's last read, the
/// objects ADDED, CHANGED (a field's value or reference) and GONE.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[schemars(transform = crate::cap::lists_1000)]
pub struct DebugHeapGraph {
    pub graph: String,
    pub session: String,
    pub expr: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub locals: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    #[schemars(length(max = 200))]
    pub nodes: Vec<HeapNode>,
    pub cut: u32,
    #[schemars(length(max = 200))]
    pub cards: Vec<HeapCard>,
    #[schemars(length(max = 200))]
    pub edges: Vec<HeapEdge>,
    #[serde(default)]
    pub cuts: Vec<HeapCut>,
    pub width: u32,
    pub height: u32,
    #[schemars(length(max = 200))]
    pub added: Vec<String>,
    #[schemars(length(max = 200))]
    pub changed: Vec<String>,
    #[schemars(length(max = 200))]
    pub gone: Vec<String>,
}

/// `debug/heap/close`: forget GRAPH.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct DebugHeapClose {
    pub graph: String,
}

/// `debug/heap/close`'s answer: whether there was such a graph.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct DebugHeapClosed {
    pub closed: bool,
}

fn text(field: &'static str, s: &str) -> Result<(), Error> {
    if s.is_empty() || s.len() > TEXT_MAX {
        return Err(invalid(field, "1 to 4096 bytes"));
    }
    Ok(())
}

fn check(p: &DebugHeap) -> Result<(), Error> {
    let locals = p.locals == Some(true);
    match (&p.graph, &p.session, &p.expr) {
        (Some(g), _, _) => text("graph", g)?,
        (None, Some(_), Some(_)) if locals => {
            return Err(invalid("expr", "no expression with locals"));
        }
        (None, Some(s), Some(e)) => {
            text("session", s)?;
            text("expr", e)?;
        }
        (None, None, _) => return Err(invalid("session", "a session (or an open graph)")),
        (None, Some(s), None) if locals || p.frame.is_some() => text("session", s)?,
        (None, Some(_), None) => {
            return Err(invalid(
                "expr",
                "an expression, a frame or locals (or an open graph)",
            ));
        }
    }
    if p.limit.is_some_and(|l| !(1..=HEAP_NODES_MAX).contains(&l)) {
        return Err(invalid("limit", "1 to 200 objects"));
    }
    if p.depth.is_some_and(|d| !(1..=HEAP_DEPTH_MAX).contains(&d)) {
        return Err(invalid("depth", "1 to 32 levels"));
    }
    Ok(())
}

fn check_close(p: &DebugHeapClose) -> Result<(), Error> {
    text("graph", &p.graph)
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "debug/heap", DebugHeap(DebugHeap) -> DebugHeapGraph,
            size: Small,
            classes: [User], writes: false, program: Never,
            doc: "the objects reachable from an expression, or from a frame's locals (the frame the first card), at the current stop as cards and edges laid out in cells (each adapter's object identity: a shared object is one card, a cycle closes); with an open graph, it read again at the current stop with what was added, changed and gone",
            check: check,
        ),
        method!(
            "debug/heap/close", DebugHeapClose(DebugHeapClose) -> DebugHeapClosed,
            size: Small,
            classes: [User], writes: false, program: Never,
            doc: "forget an open heap graph",
            check: check_close,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use crate::registry::{self, Class};
    use serde_json::json;

    #[test]
    fn heap_is_the_users_and_takes_an_expression_or_a_graph() {
        let m = registry::find("debug/heap").expect("debug/heap is registered");
        assert!(m.allows(Class::User) && !m.allows(Class::Agent));
        assert!((m.decode)(&json!({"session": "d1", "expr": "a.next"})).is_ok());
        assert!((m.decode)(&json!({"graph": "h1"})).is_ok());
        assert!((m.decode)(&json!({"session": "d1", "locals": true})).is_ok());
        assert!((m.decode)(&json!({"session": "d1", "frame": 3})).is_ok());
        for (bad, path) in [
            (json!({"expr": "a"}), "session"),
            (json!({"session": "d1"}), "expr"),
            (json!({"session": "d1", "locals": false}), "expr"),
            (
                json!({"session": "d1", "expr": "a", "locals": true}),
                "expr",
            ),
            (json!({"graph": "h1", "limit": 201}), "limit"),
            (json!({"graph": "h1", "depth": 0}), "depth"),
        ] {
            assert_eq!(
                (m.decode)(&bad).err().and_then(|e| e.path).as_deref(),
                Some(path)
            );
        }
        let c = registry::find("debug/heap/close").expect("debug/heap/close is registered");
        assert!((c.decode)(&json!({"graph": ""})).is_err());
    }
}
