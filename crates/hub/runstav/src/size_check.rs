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

/// Push the path of every array under V that has no `maxItems`; one that is a property of the result root is
/// left out when PAGED.
fn unbounded(
    v: &Value,
    root: &Value,
    path: &str,
    at: At,
    paged: bool,
    seen: &mut Vec<String>,
    out: &mut Vec<String>,
) {
    if let Some(name) = v
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|r| r.strip_prefix("#/$defs/"))
    {
        if seen.iter().any(|s| s == name) {
            return;
        }
        seen.push(name.to_string());
        if let Some(d) = root.get("$defs").and_then(|d| d.get(name)) {
            unbounded(d, root, path, at, paged, seen, out);
        }
        seen.pop();
        return;
    }
    if is_array(v) {
        if v.get("maxItems").is_none() && !(paged && at.prop_of_root) {
            out.push(path.to_string());
        }
        if let Some(items) = v.get("items") {
            let inner = At {
                root: false,
                prop_of_root: false,
            };
            unbounded(items, root, &format!("{path}[]"), inner, paged, seen, out);
        }
    }
    if let Some(props) = v.get("properties").and_then(Value::as_object) {
        for (k, p) in props {
            let inner = At {
                root: false,
                prop_of_root: at.root,
            };
            unbounded(p, root, &format!("{path}.{k}"), inner, paged, seen, out);
        }
    }
    for key in ["allOf", "anyOf", "oneOf"] {
        for s in v.get(key).and_then(Value::as_array).into_iter().flatten() {
            unbounded(s, root, path, at, paged, seen, out);
        }
    }
    if let Some(extra) = v.get("additionalProperties").filter(|a| a.is_object()) {
        let inner = At {
            root: false,
            prop_of_root: false,
        };
        unbounded(extra, root, &format!("{path}.*"), inner, paged, seen, out);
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
            let mut out = Vec::new();
            let at = At {
                root: true,
                prop_of_root: false,
            };
            unbounded(root, root, "", at, paged, &mut Vec::new(), &mut out);
            bad.extend(
                out.into_iter()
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
