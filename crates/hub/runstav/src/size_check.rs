//! The reply-size rules of the registry (docs/develop/hub.md, "Reply size"), as tests over every method's schemas:
//! each method says its size class, and a result never holds a list without a bound, unless the method pages it.

use crate::line::REPLY_BUDGET;
use crate::registry::{Size, registry};
use serde_json::Value;

/// Where a schema value sits: the root of the result, or a property of that root (a page's item list is one).
#[derive(Clone, Copy)]
struct At {
    root: bool,
    prop_of_root: bool,
}

fn is_array(v: &Value) -> bool {
    match v.get("type") {
        Some(Value::String(t)) => t == "array",
        Some(Value::Array(ts)) => ts.iter().any(|t| t == "array"),
        _ => v.get("items").is_some(),
    }
}

/// Push the path of every array under V that has no `maxItems`, with the named type that holds it (OWNER, the nearest
/// `$defs` entry above it), so that the list of a run is the list of types and fields to bound; one that is a
/// property of the result root is left out when PAGED.
struct Scan<'a> {
    root: &'a Value,
    paged: bool,
    seen: Vec<String>,
    out: Vec<String>,
}

impl Scan<'_> {
    fn walk(&mut self, v: &Value, path: &str, owner: &str, at: At) {
        if let Some(name) = v
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(|r| r.strip_prefix("#/$defs/"))
        {
            if self.seen.iter().any(|s| s == name) {
                return;
            }
            self.seen.push(name.to_string());
            if let Some(d) = self.root.get("$defs").and_then(|d| d.get(name)) {
                self.walk(d, path, name, at);
            }
            self.seen.pop();
            return;
        }
        let inner = At {
            root: false,
            prop_of_root: false,
        };
        if is_array(v) {
            if v.get("maxItems").is_none() && !(self.paged && at.prop_of_root) {
                self.out.push(format!("{path} <{owner}>"));
            }
            if let Some(items) = v.get("items") {
                self.walk(items, &format!("{path}[]"), owner, inner);
            }
        }
        if let Some(props) = v.get("properties").and_then(Value::as_object) {
            for (k, p) in props {
                let of_root = At {
                    root: false,
                    prop_of_root: at.root,
                };
                self.walk(p, &format!("{path}.{k}"), owner, of_root);
            }
        }
        for key in ["allOf", "anyOf", "oneOf"] {
            for s in v.get(key).and_then(Value::as_array).into_iter().flatten() {
                self.walk(s, path, owner, at);
            }
        }
        if let Some(extra) = v.get("additionalProperties").filter(|a| a.is_object()) {
            self.walk(extra, &format!("{path}.*"), owner, inner);
        }
    }
}

fn props_of(schema: &Value) -> Vec<String> {
    fn collect(v: &Value, root: &Value, out: &mut Vec<String>, depth: usize) {
        if depth > 8 {
            return;
        }
        if let Some(name) = v
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(|r| r.strip_prefix("#/$defs/"))
        {
            if let Some(d) = root.get("$defs").and_then(|d| d.get(name)) {
                collect(d, root, out, depth + 1);
            }
            return;
        }
        if let Some(p) = v.get("properties").and_then(Value::as_object) {
            out.extend(p.keys().cloned());
        }
        for key in ["allOf", "anyOf", "oneOf"] {
            for s in v.get(key).and_then(Value::as_array).into_iter().flatten() {
                collect(s, root, out, depth + 1);
            }
        }
    }
    let mut out = Vec::new();
    collect(schema, schema, &mut out, 0);
    out
}

#[test]
fn every_array_of_a_result_has_a_bound_unless_its_method_pages_it() {
    saman::entry(|_| {
        let mut bad = Vec::new();
        for m in registry() {
            let schema = (m.result)();
            let root = schema.as_value();
            let paged = matches!(m.size, Size::Paged { .. });
            let at = At {
                root: true,
                prop_of_root: false,
            };
            let mut scan = Scan {
                root,
                paged,
                seen: Vec::new(),
                out: Vec::new(),
            };
            scan.walk(root, "", "result", at);
            bad.extend(
                scan.out
                    .into_iter()
                    .map(|p| format!("{} [{}]: {p}", m.name, m.size.word())),
            );
        }
        assert!(
            bad.is_empty(),
            "{} result arrays have no maxItems and no page:\n{}",
            bad.len(),
            bad.join("\n")
        );
    })
    .unwrap();
}

/// The number under KEY in the schema of property NAME of SCHEMA's root, following one `$ref` of the root and of the
/// property; none when the property or the key is missing.
fn bound_of(schema: &Value, name: &str, key: &str) -> Option<u64> {
    fn deref<'a>(v: &'a Value, root: &'a Value) -> &'a Value {
        v.get("$ref")
            .and_then(Value::as_str)
            .and_then(|r| r.strip_prefix("#/$defs/"))
            .and_then(|n| root.get("$defs").and_then(|d| d.get(n)))
            .unwrap_or(v)
    }
    fn find(v: &Value, root: &Value, key: &str, depth: usize) -> Option<u64> {
        if depth > 4 {
            return None;
        }
        let v = deref(v, root);
        if let Some(n) = v.get(key).and_then(Value::as_u64) {
            return Some(n);
        }
        ["anyOf", "oneOf", "allOf"]
            .iter()
            .filter_map(|k| v.get(k).and_then(Value::as_array))
            .flatten()
            .find_map(|s| find(s, root, key, depth + 1))
    }
    let top = deref(schema, schema);
    let prop = top.get("properties")?.get(name)?;
    find(prop, schema, key, 0)
}

/// A top-k method is `Small` with a cap (condition of the manager, 2026-12-16): the schema's `maximum` of its count
/// is at most the `maxItems` of the list it fills, so a request the schema allows is never cut.
#[test]
fn the_count_a_top_k_method_allows_fits_the_list_it_fills() {
    saman::entry(|_| {
        let cases = [
            ("search/query", "k", "hits"),
            ("search/symbols", "k", "symbols"),
            ("search/commits", "k", "commits"),
            ("search/files", "n", "files"),
            // read from an id on (`since`, `last`, `more`): a small method that the caller loops on
            ("events/since", "limit", "events"),
            // read backwards or from a step on (`next`): small methods that the caller loops on
            ("timeline/get", "limit", "steps"),
            ("agents/slice", "n", "steps"),
        ];
        let mut bad = Vec::new();
        for (name, count, list) in cases {
            let Some(m) = registry().iter().find(|m| m.name == name) else {
                bad.push(format!("{name}: no such method"));
                continue;
            };
            let params = (m.params)();
            let result = (m.result)();
            let max = bound_of(params.as_value(), count, "maximum");
            let cap = bound_of(result.as_value(), list, "maxItems");
            match (max, cap) {
                (Some(max), Some(cap)) if max <= cap => {}
                _ => bad.push(format!(
                    "{name}: `{count}` maximum {max:?} must be at most the maxItems {cap:?} of `{list}`"
                )),
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    })
    .unwrap();
}

#[test]
fn a_paged_method_takes_limit_and_cursor_and_answers_next() {
    saman::entry(|_| {
        let mut bad = Vec::new();
        for m in registry() {
            let Size::Paged { default, max } = m.size else {
                continue;
            };
            let params = props_of((m.params)().as_value());
            let result = props_of((m.result)().as_value());
            for want in ["limit", "cursor"] {
                if !params.iter().any(|p| p == want) {
                    bad.push(format!("{}: params have no `{want}`", m.name));
                }
            }
            if !result.iter().any(|p| p == "next") {
                bad.push(format!("{}: the result has no `next`", m.name));
            }
            if default == 0 || default > max {
                bad.push(format!("{}: default {default} is not in 1..={max}", m.name));
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    })
    .unwrap();
}

#[test]
fn a_ranged_method_takes_a_byte_count_inside_the_reply_budget() {
    saman::entry(|_| {
        let mut bad = Vec::new();
        for m in registry() {
            let Size::Ranged { default_bytes } = m.size else {
                continue;
            };
            let params = props_of((m.params)().as_value());
            if !params.iter().any(|p| p == "max_bytes" || p == "tail_bytes") {
                bad.push(format!(
                    "{}: params have no `max_bytes` or `tail_bytes`",
                    m.name
                ));
            }
            if default_bytes == 0 || default_bytes as usize > REPLY_BUDGET {
                bad.push(format!(
                    "{}: default_bytes {default_bytes} is not in 1..={REPLY_BUDGET}",
                    m.name
                ));
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    })
    .unwrap();
}
