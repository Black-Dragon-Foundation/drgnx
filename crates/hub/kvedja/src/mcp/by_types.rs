//! What the language server adds to the answers of the `code` tool: which uses of a name it confirms (`usages`), and the
//! type of a name (`type`). The hub asks the server; this module reads and shows what it said.

use std::collections::BTreeSet;

use mimir::{ArgsError, BoxFuture, Fail, Tool, ToolResult};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{SearchCtx, arg_err, decode_as, rel_ok, view_root, worktree_ok, worktree_schema};

/// What the hub added to the answer of `search/usages`.
#[derive(Debug, Default)]
pub struct Types {
    /// The language server that was asked.
    server: Option<String>,
    /// Why no server confirms a use, when one is named for the language.
    none: Option<String>,
    /// The lines that the server confirms, by file.
    lines: BTreeSet<(String, u32)>,
}

impl Types {
    /// Takes the hub's keys out of ANSWER: `types`, `no_types` and `by_types` (`[[PATH, LINE]]`).
    pub fn take(answer: &mut Value) -> Types {
        let Some(answer) = answer.as_object_mut() else {
            return Types::default();
        };
        let text = |v: Option<Value>| v.and_then(|v| v.as_str().map(str::to_owned));
        let server = text(answer.remove("types"));
        let none = text(answer.remove("no_types"));
        let lines = answer.remove("by_types");
        let lines = lines.as_ref().and_then(Value::as_array);
        let line = |v: &Value| {
            let line = u32::try_from(v[1].as_u64()?).ok()?;
            Some((v[0].as_str()?.to_owned(), line))
        };
        Types {
            server,
            none,
            lines: lines.into_iter().flatten().filter_map(line).collect(),
        }
    }

    /// The end of a name's head line: how its uses were found.
    pub(super) fn head(&self) -> String {
        match (&self.server, &self.none) {
            (Some(id), _) => {
                format!("usages by name; `by types`: the language server {id} confirms it")
            }
            (None, Some(why)) => format!("usages by name only ({why})"),
            (None, None) => "usages by name only".to_owned(),
        }
    }

    /// The mark of the use on LINE of PATH: nothing while no server was asked.
    pub(super) fn mark(&self, path: &str, line: u32) -> &'static str {
        match &self.server {
            None => "",
            Some(_) if self.lines.contains(&(path.to_owned(), line)) => "  by types",
            Some(_) => "  by name",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TypeArgs {
    name: String,
    path: String,
    line: u32,
    #[serde(default)]
    worktree: Option<String>,
}

fn decode(args: &Value) -> Result<TypeArgs, ArgsError> {
    let a: TypeArgs = decode_as(args)?;
    if a.name.is_empty() || a.name.len() > 200 {
        return Err(arg_err("name", "a name of 1 to 200 characters"));
    }
    if !rel_ok(&a.path) {
        return Err(arg_err("path", "a file, relative to the project"));
    }
    if a.line == 0 {
        return Err(arg_err("line", "lines count from 1"));
    }
    worktree_ok(&a.worktree)?;
    Ok(a)
}

/// The `type` op of `code`.
pub(super) struct TypeOf;

impl Tool<SearchCtx> for TypeOf {
    fn name(&self) -> &'static str {
        "type_of"
    }

    fn description(&self) -> &'static str {
        "The type of the name on a line of a file, as the language server of the file says it. It waits for no \
         server that loads."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "name": {"type": "string", "minLength": 1, "maxLength": 200},
                "path": {"type": "string", "description": "a file, relative to the project"},
                "line": {"type": "integer", "minimum": 1},
                "worktree": worktree_schema()
            },
            "required": ["name", "path", "line"],
            "additionalProperties": false
        })
    }

    fn check(&self, args: &Value) -> Result<(), ArgsError> {
        decode(args).map(drop)
    }

    fn call<'a>(&'a self, ctx: &'a SearchCtx, args: Value) -> BoxFuture<'a, ToolResult> {
        Box::pin(async move {
            let a = match decode(&args) {
                Ok(a) => a,
                Err(e) => return ToolResult::Err(e.into()),
            };
            let root = match view_root(ctx, a.worktree.as_deref()).await {
                Ok(r) => r,
                Err(e) => return ToolResult::Err(e),
            };
            let session = ctx.session.as_deref();
            let said = ctx
                .backend
                .type_of(&root, session, &a.path, a.line, &a.name)
                .await;
            match said {
                Ok(text) => ToolResult::Ok {
                    text,
                    structured: None,
                },
                Err(e) => ToolResult::Err(e),
            }
        })
    }
}

/// The refusal of a backend that runs no language server.
pub(super) fn no_server() -> Fail {
    Fail::refused("this hub runs no language server")
}

#[cfg(test)]
mod tests {
    use super::*;

    // Proves: an answer of usages says of each use whether the server confirms it, or why none does.
    #[test]
    fn a_use_says_how_it_was_found() {
        let mut answer = json!({"types": "pyright", "by_types": [["a.py", 3]], "usages": []});
        let types = Types::take(&mut answer);
        assert_eq!(answer, json!({"usages": []}));
        assert!(types.head().contains("pyright"), "{}", types.head());
        assert_eq!(types.mark("a.py", 3), "  by types");
        assert_eq!(types.mark("a.py", 4), "  by name");
        let off = Types::take(&mut json!({"no_types": "it is off"}));
        assert_eq!(off.head(), "usages by name only (it is off)");
        assert_eq!(off.mark("a.py", 3), "");
    }
}
