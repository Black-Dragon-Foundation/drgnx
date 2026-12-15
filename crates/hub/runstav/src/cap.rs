//! The one cutter of lists (docs/develop/hub.md, "Reply size"): every value the hub sends to a connection, an answer or
//! an event, passes [`Caps::cut`] with the caps of its schema (`maxItems` of each array).  An array over its cap is cut
//! to it and the cut is named in the envelope's `truncated` (`[{path, left}]`, `left` exact), so a client sees that
//! the list is not whole; it is never an error.  A cut also means a cap or a size class is wrong (the lists that grow
//! page, the others are small by nature), so the sender logs one warning for it (method, path, count).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One list that was cut: PATH is where it is in the value (`.sessions[].queue`: `[]` is each item, `.*` each value
/// of a map) and LEFT how many items were left out.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct Truncated {
    pub path: String,
    pub left: u64,
}

/// What the caps of one schema look like, for the walk.
#[derive(Debug)]
enum Node {
    /// Nothing under here has a cap.
    Skip,
    Array {
        max: Option<usize>,
        item: Box<Node>,
    },
    Object(Vec<(String, Node)>),
    /// The values of a map.
    Map(Box<Node>),
    /// One of several shapes (`anyOf`, `oneOf`, `allOf`, or an object that also has properties): each applies where its
    /// shape matches the value.
    Any(Vec<Node>),
}

impl Node {
    fn skip(&self) -> bool {
        matches!(self, Node::Skip)
    }
}

/// The caps of one schema (a method's result or an event's data), built once.
#[derive(Debug)]
pub struct Caps(Node);

const MAX_DEPTH: usize = 24;

fn is_array(v: &Value) -> bool {
    match v.get("type") {
        Some(Value::String(t)) => t == "array",
        Some(Value::Array(ts)) => ts.iter().any(|t| t == "array"),
        _ => v.get("items").is_some(),
    }
}

fn build(v: &Value, root: &Value, seen: &mut Vec<String>, depth: usize) -> Node {
    if depth > MAX_DEPTH {
        return Node::Skip;
    }
    if let Some(name) = v
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|r| r.strip_prefix("#/$defs/"))
    {
        if seen.iter().any(|s| s == name) {
            return Node::Skip;
        }
        let Some(def) = root.get("$defs").and_then(|d| d.get(name)) else {
            return Node::Skip;
        };
        seen.push(name.to_string());
        let n = build(def, root, seen, depth + 1);
        seen.pop();
        return n;
    }
    let mut parts = Vec::new();
    if is_array(v) {
        let item = v
            .get("items")
            .map_or(Node::Skip, |i| build(i, root, seen, depth + 1));
        let max = v
            .get("maxItems")
            .and_then(Value::as_u64)
            .map(|m| m as usize);
        if max.is_some() || !item.skip() {
            parts.push(Node::Array {
                max,
                item: Box::new(item),
            });
        }
    }
    if let Some(props) = v.get("properties").and_then(Value::as_object) {
        let fields: Vec<(String, Node)> = props
            .iter()
            .map(|(k, p)| (k.clone(), build(p, root, seen, depth + 1)))
            .filter(|(_, n)| !n.skip())
            .collect();
        if !fields.is_empty() {
            parts.push(Node::Object(fields));
        }
    }
    if let Some(extra) = v.get("additionalProperties").filter(|a| a.is_object()) {
        let n = build(extra, root, seen, depth + 1);
        if !n.skip() {
            parts.push(Node::Map(Box::new(n)));
        }
    }
    for key in ["allOf", "anyOf", "oneOf"] {
        for s in v.get(key).and_then(Value::as_array).into_iter().flatten() {
            let n = build(s, root, seen, depth + 1);
            if !n.skip() {
                parts.push(n);
            }
        }
    }
    match parts.len() {
        0 => Node::Skip,
        1 => parts.remove(0),
        _ => Node::Any(parts),
    }
}

impl Caps {
    /// The caps of SCHEMA (a JSON Schema document with its `$defs`).
    pub fn of(schema: &Value) -> Caps {
        Caps(build(schema, schema, &mut Vec::new(), 0))
    }

    /// Cut every array of V over its cap; the lists that were cut, with the count left out.
    pub fn cut(&self, v: &mut Value) -> Vec<Truncated> {
        let mut out = Vec::new();
        if !self.0.skip() {
            walk(&self.0, v, &mut String::new(), &mut out);
        }
        out
    }
}

fn walk(node: &Node, v: &mut Value, path: &mut String, out: &mut Vec<Truncated>) {
    match (node, v) {
        (Node::Array { max, item }, Value::Array(items)) => {
            if let Some(m) = max
                && items.len() > *m
            {
                out.push(Truncated {
                    path: path.clone(),
                    left: (items.len() - m) as u64,
                });
                items.truncate(*m);
            }
            if !item.skip() {
                let keep = path.len();
                path.push_str("[]");
                for i in items.iter_mut() {
                    walk(item, i, path, out);
                }
                path.truncate(keep);
            }
        }
        (Node::Object(fields), Value::Object(o)) => {
            for (k, n) in fields {
                if let Some(c) = o.get_mut(k) {
                    let keep = path.len();
                    path.push('.');
                    path.push_str(k);
                    walk(n, c, path, out);
                    path.truncate(keep);
                }
            }
        }
        (Node::Map(n), Value::Object(o)) => {
            let keep = path.len();
            path.push_str(".*");
            for c in o.values_mut() {
                walk(n, c, path, out);
            }
            path.truncate(keep);
        }
        (Node::Any(nodes), v) => {
            // each shape that matches cuts; a list that two shapes name is cut by the first, and the second sees it whole
            for n in nodes {
                walk(n, v, path, out);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema(n: usize, m: usize) -> Value {
        json!({
            "type": "object",
            "properties": {
                "rows": {"type": "array", "maxItems": n, "items": {"$ref": "#/$defs/Row"}},
                "free": {"type": "array", "items": {"type": "integer"}}
            },
            "$defs": {"Row": {
                "type": "object",
                "properties": {
                    "tags": {"type": ["array", "null"], "maxItems": m, "items": {"type": "string"}},
                    "by": {"type": "object", "additionalProperties":
                        {"type": "array", "maxItems": m, "items": {"type": "integer"}}}
                }
            }}
        })
    }

    /// For every cap N and M, every list length and a nested list: nothing is over its cap after the cut, and the
    /// `left` of each cut is exact.
    #[test]
    fn the_walker_cuts_to_every_cap_and_counts_what_it_left() {
        for n in [0usize, 1, 3, 8] {
            for m in [0usize, 1, 2, 5] {
                let caps = Caps::of(&schema(n, m));
                for rows in 0..=(n + 4) {
                    for tags in 0..=(m + 3) {
                        let row = |_| {
                            json!({"tags": (0..tags).collect::<Vec<_>>(),
                                   "by": {"a": (0..tags).collect::<Vec<_>>()}})
                        };
                        let mut v = json!({"rows": (0..rows).map(row).collect::<Vec<_>>(), "free": (0..1000).collect::<Vec<_>>()});
                        let cuts = caps.cut(&mut v);
                        let kept = rows.min(n);
                        assert_eq!(v["rows"].as_array().unwrap().len(), kept);
                        assert_eq!(v["free"].as_array().unwrap().len(), 1000, "no cap, no cut");
                        let row_cut = cuts.iter().find(|c| c.path == ".rows");
                        assert_eq!(
                            row_cut.map(|c| c.left),
                            (rows > n).then(|| (rows - n) as u64)
                        );
                        let tag_left = tags.saturating_sub(m) as u64;
                        let tag_cuts: Vec<&Truncated> =
                            cuts.iter().filter(|c| c.path == ".rows[].tags").collect();
                        let map_cuts: Vec<&Truncated> =
                            cuts.iter().filter(|c| c.path == ".rows[].by.*").collect();
                        let want = if tag_left > 0 { kept } else { 0 };
                        assert_eq!(tag_cuts.len(), want, "n={n} m={m} rows={rows} tags={tags}");
                        assert_eq!(map_cuts.len(), want);
                        assert!(tag_cuts.iter().chain(&map_cuts).all(|c| c.left == tag_left));
                        for r in v["rows"].as_array().unwrap() {
                            assert!(r["tags"].as_array().unwrap().len() <= m);
                            assert!(r["by"]["a"].as_array().unwrap().len() <= m);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_value_under_its_caps_is_not_touched_and_a_recursive_schema_ends() {
        let caps = Caps::of(&schema(4, 4));
        let mut v = json!({"rows": [{"tags": ["a"], "by": {}}], "free": []});
        let before = v.clone();
        assert!(caps.cut(&mut v).is_empty());
        assert_eq!(v, before);
        let tree = json!({
            "$ref": "#/$defs/Node",
            "$defs": {"Node": {"type": "object", "properties": {
                "kids": {"type": "array", "maxItems": 2, "items": {"$ref": "#/$defs/Node"}}}}}
        });
        let caps = Caps::of(&tree);
        let mut v = json!({"kids": [{"kids": [1, 2, 3]}, 5, 6]});
        let cuts = caps.cut(&mut v);
        assert_eq!(
            cuts,
            [Truncated {
                path: ".kids".into(),
                left: 1
            }]
        );
    }
}
