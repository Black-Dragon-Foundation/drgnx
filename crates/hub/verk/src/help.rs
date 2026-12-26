//! The text of `op=help`: each op of a tool with its arguments, their types and which are required. It is made from the
//! argument schema of the body that runs the op, so there is one definition of the arguments.

use mimir::tool::ArgsError;
use serde_json::Value;

use super::table::Writes;

/// The word in help for what the op does to records and files.
fn effect(writes: Writes) -> &'static str {
    match writes {
        Writes::None => "reads",
        _ => "writes",
    }
}

/// One op's line: `OP (reads): NAME*: TYPE, NAME: TYPE`; `*` marks a required argument.
pub(crate) fn line(op: &str, writes: Writes, schema: &Value) -> String {
    let required: Vec<&str> = schema["required"]
        .as_array()
        .map(|r| r.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut args: Vec<String> = Vec::new();
    if let Some(properties) = schema["properties"].as_object() {
        // the required ones first
        let mut names: Vec<&String> = properties.keys().collect();
        names.sort_by_key(|n| !required.contains(&n.as_str()));
        for name in names {
            let mark = if required.contains(&name.as_str()) {
                "*"
            } else {
                ""
            };
            args.push(format!(
                "{name}{mark}: {}",
                kind_of(schema, &properties[name])
            ));
        }
    }
    let args = if args.is_empty() {
        "no args".to_owned()
    } else {
        args.join(", ")
    };
    format!("{op} ({}): {args}", effect(writes))
}

/// The op that `op=help` is asked about: `args` is empty (every op) or `{op}` with one of OPS.
pub(crate) fn asked<'a>(args: &Value, ops: &[&'a str]) -> Result<Option<&'a str>, ArgsError> {
    let Some(object) = args.as_object() else {
        return Ok(None);
    };
    if let Some(key) = object.keys().find(|k| k.as_str() != "op") {
        return Err(ArgsError {
            path: format!("args.{key}"),
            message: "unknown key: op=help takes op".into(),
        });
    }
    let Some(op) = object.get("op") else {
        return Ok(None);
    };
    ops.iter()
        .copied()
        .find(|o| op.as_str() == Some(o))
        .map(Some)
        .ok_or_else(|| ArgsError {
            path: "args.op".into(),
            message: format!("an op of this tool: {}", ops.join(", ")),
        })
}

/// The type of the property P of the schema ROOT, in a few words: the words of a closed list, `[T]` for a list, the keys
/// of an object.
fn kind_of(root: &Value, p: &Value) -> String {
    if let Some(reference) = p["$ref"].as_str() {
        let name = reference.rsplit('/').next().unwrap_or_default();
        let target = if root["$defs"][name].is_null() {
            &root["definitions"][name]
        } else {
            &root["$defs"][name]
        };
        return kind_of(root, target);
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(of) = p[key].as_array() {
            let kinds: Vec<String> = of
                .iter()
                .filter(|v| v["type"] != "null")
                .map(|v| kind_of(root, v))
                .collect();
            return kinds.join("|");
        }
    }
    if let Some(words) = p["enum"].as_array() {
        let words: Vec<&str> = words.iter().filter_map(Value::as_str).collect();
        return words.join("|");
    }
    if let Some(word) = p["const"].as_str() {
        return word.to_owned();
    }
    let kind = match &p["type"] {
        Value::String(t) => t.clone(),
        Value::Array(of) => of
            .iter()
            .filter_map(Value::as_str)
            .find(|t| *t != "null")
            .unwrap_or("value")
            .to_owned(),
        _ => "value".to_owned(),
    };
    match kind.as_str() {
        "array" => format!("[{}]", kind_of(root, &p["items"])),
        "object" => match p["properties"].as_object() {
            Some(properties) => {
                let keys: Vec<&str> = properties.keys().map(String::as_str).collect();
                format!("{{{}}}", keys.join(", "))
            }
            None => "object".to_owned(),
        },
        _ => kind,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_line_names_each_arg_its_type_and_the_required_ones() {
        let schema = json!({
            "type": "object",
            "properties": {
                "body": {"type": ["string", "null"]},
                "id": {"type": "string"},
                "scope": {"enum": ["code", "docs"], "type": "string"},
                "handles": {"type": "array", "items": {"type": "string"}},
                "at": {"anyOf": [{"$ref": "#/$defs/Place"}, {"type": "null"}]}
            },
            "$defs": {"Place": {"type": "object", "properties": {"line": {}, "path": {}}}},
            "required": ["id"]
        });
        assert_eq!(
            line("get", Writes::None, &schema),
            "get (reads): id*: string, body: string, scope: code|docs, handles: [string], at: {line, path}"
        );
        assert_eq!(
            line("status", Writes::Bound, &json!({"type": "object"})),
            "status (writes): no args"
        );
    }

    #[test]
    fn help_takes_the_name_of_one_op_of_the_tool_and_nothing_else() {
        let ops = ["a", "b"];
        assert_eq!(asked(&json!({}), &ops), Ok(None));
        assert_eq!(asked(&json!({"op": "b"}), &ops), Ok(Some("b")));
        assert_eq!(
            asked(&json!({"op": "zz"}), &ops).map_err(|e| e.path),
            Err("args.op".to_owned())
        );
        assert_eq!(
            asked(&json!({"tool": "a"}), &ops).map_err(|e| e.path),
            Err("args.tool".to_owned())
        );
    }
}
