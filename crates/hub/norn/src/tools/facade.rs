//! The few tools an agent lists: `work`, `memory` and the rare ones, each a facade over the tools of its ops, and `tools`,
//! which shows an op's arguments, lists the rare tools and loads one. An agent pays for a tool list in its context, so the
//! hub lists a handful of tools that take `{op, args}` and keeps the schemas of the ops out of it.
//!
//! [`fold`] turns the list of tools a caller may use (the bodies of [`super::table::TOOL_TABLE`]) into that list:
//!
//! - a body whose row has an op is an op of its tool (`plan_write` is `work op=plan_write`); the facade of a tool holds
//!   the bodies it has now, so a caller of a lower tier has fewer ops, and an op it lacks is refused with the op's name
//!   and its tier ([`super::table::op_at`]);
//! - the **rare** tools ([`RARE`]) are listed only after `tools op=load` named them: the call marks the tool in the
//!   connection's [`Loader`], and the connection builds its list again and tells its client the list changed;
//! - a body with no op (the hub-only tools) and `code` (which has its ops itself) stay as they are.
//!
//! Each op runs its own body with the arguments `args`, so the guard, the role check and the hooks of the body are the
//! ones that were: a hub wraps the bodies before it folds them.

use mimir::{ArgsError, BoxFuture, Tool, ToolResult};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use super::table::{self, ToolRow};
use super::{Ctx, ToolTier};

/// The tools an agent lists only after it loads them.
pub const RARE: [&str; 4] = ["queue", "lane", "debug", "conflict"];

/// The ops of the tool `tools`.
pub const TOOLS_OPS: [&str; 3] = ["help", "list", "load"];

/// The list of the bodies a facade folds, shared by every facade of one fold.
pub type Bodies = Arc<[Box<dyn Tool<Ctx>>]>;

/// The rare tools one connection loaded. `tools op=load` adds to it and wakes the connection, which folds its list again.
#[derive(Default)]
pub struct Loader {
    loaded: Mutex<BTreeSet<String>>,
    changed: tokio::sync::Notify,
}

impl Loader {
    /// The rare tools loaded so far.
    pub fn loaded(&self) -> BTreeSet<String> {
        saman::lock(&self.loaded).clone()
    }

    /// TOOL is loaded now; whether it was new. The connection wakes when it was.
    fn load(&self, tool: &str) -> bool {
        let new = saman::lock(&self.loaded).insert(tool.to_owned());
        if new {
            self.changed.notify_one();
        }
        new
    }

    /// Wait until a tool is loaded.
    pub async fn changed(&self) {
        self.changed.notified().await;
    }
}

/// A call's answer: TEXT.
fn ok(text: impl Into<String>) -> ToolResult {
    ToolResult::Ok {
        text: text.into(),
        structured: None,
    }
}

/// What a facade says of itself in a tool list: at most 160 bytes.
fn description_of(tool: &str) -> &'static str {
    match tool {
        "work" => {
            "Tasks, plans, records, the loop, notes, asks and reports. op names the step; `tools op=help` shows its args."
        }
        "memory" => {
            "The project's memory and research: recall, write, forget. op names the step; `tools op=help` shows its args."
        }
        "queue" => "The merge queue: op read, or write (the manager).",
        "lane" => "Lanes (a branch's resume state) and the flake register: op read, write, flake.",
        "debug" => "The debugger: op read, probe, fork, live, hypothesis, fix.",
        "conflict" => "A conflicted record: op read, resolve.",
        _ => "",
    }
}

/// The `{op, args}` of a call: the op as the caller wrote it and the arguments as an object (none: an empty one).
fn parts(call: &Value) -> Result<(&str, Value), ArgsError> {
    let err = |path: &str, message: String| ArgsError {
        path: path.to_string(),
        message,
    };
    let Some(obj) = call.as_object() else {
        return Err(err("arguments", "an object with an `op`".into()));
    };
    if let Some(k) = obj.keys().find(|k| *k != "op" && *k != "args") {
        return Err(err(k, "unknown key".into()));
    }
    let Some(op) = obj.get("op").and_then(Value::as_str) else {
        return Err(err("op", "the name of an op".into()));
    };
    match obj.get("args") {
        None | Some(Value::Null) => Ok((op, json!({}))),
        Some(a) if a.is_object() => Ok((op, a.clone())),
        Some(_) => Err(err("args", "an object".into())),
    }
}

/// The schema of every facade: `op` (one of the ops it has) and `args` (an object).
fn schema_of(ops: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": {
            "op": {"type": "string", "enum": ops},
            "args": {"type": "object"}
        },
        "required": ["op"],
        "additionalProperties": false
    })
}

/// One tool of ops: the bodies it runs, by op.
struct Facade {
    tool: &'static str,
    tier: ToolTier,
    bodies: Bodies,
    /// The op and the index of its body in `bodies`, in table order.
    ops: Vec<(&'static str, usize)>,
}

impl Facade {
    /// The body of OP, or why there is none: the op's tier, or the ops there are.
    fn body(&self, op: &str) -> Result<&dyn Tool<Ctx>, ArgsError> {
        if let Some((_, i)) = self.ops.iter().find(|(o, _)| *o == op) {
            return Ok(&*self.bodies[*i]);
        }
        let why = match table::op_at(self.tier, self.tool, op) {
            // the op is the table's and the tier's, but this list has no body for it (the debugger of a folder with none)
            Ok(_) => format!("{op} is not served to this caller now"),
            Err(e) => e.to_string(),
        };
        Err(ArgsError {
            path: "op".into(),
            message: why,
        })
    }
}

impl Tool<Ctx> for Facade {
    fn name(&self) -> &str {
        self.tool
    }

    fn description(&self) -> &str {
        description_of(self.tool)
    }

    fn input_schema(&self) -> Value {
        let ops: Vec<&str> = self.ops.iter().map(|(o, _)| *o).collect();
        schema_of(&ops)
    }

    /// An op may answer with structured content (its own shape): the server passes it only for a tool that has an
    /// output schema, so a facade has the open one.
    fn output_schema(&self) -> Option<Value> {
        Some(json!({"type": "object"}))
    }

    fn check(&self, args: &Value) -> Result<(), ArgsError> {
        let (op, args) = parts(args)?;
        self.body(op)?.check(&args).map_err(|e| ArgsError {
            path: format!("args.{}", e.path),
            message: e.message,
        })
    }

    fn call<'a>(&'a self, ctx: &'a Ctx, args: Value) -> BoxFuture<'a, ToolResult> {
        Box::pin(async move {
            let (op, args) = match parts(&args) {
                Ok(p) => p,
                Err(e) => return ToolResult::Err(e.to_string()),
            };
            match self.body(op) {
                Ok(body) => body.call(ctx, args).await,
                Err(e) => ToolResult::Err(e.to_string()),
            }
        })
    }
}

/// The tool `tools`: `help` (the arguments of an op), `list` (the rare tools) and `load` (list one of them).
struct ToolsTool {
    tier: ToolTier,
    bodies: Bodies,
    loader: Arc<Loader>,
}

impl ToolsTool {
    /// The rare tools these bodies have, each with its ops.
    fn rare(&self) -> Vec<(&'static str, Vec<&'static str>)> {
        RARE.iter()
            .filter_map(|tool| {
                let ops: Vec<&'static str> = ops_of(&self.bodies, tool)
                    .into_iter()
                    .map(|(o, _)| o)
                    .collect();
                (!ops.is_empty()).then_some((*tool, ops))
            })
            .collect()
    }

    fn help(&self, args: &Value) -> ToolResult {
        let tool = args.get("tool").and_then(Value::as_str).unwrap_or_default();
        let op = args.get("op").and_then(Value::as_str).unwrap_or_default();
        if tool == "tools" {
            return ok(format!(
                "tools: op help {{tool, op}} shows the arguments of an op; list shows the rare tools; load {{tool}} lists one of them ({}).",
                RARE.join(", ")
            ));
        }
        if tool == "code" {
            return ok(
                "code: op search, files, symbols, outline, map, usages, commits, commit, index, status, why, at, bases, searches; \
                 args are the arguments of that question (a `query`, a `path`, a `name`; `worktree` names a worktree).",
            );
        }
        let Some(row) = table::op_row(tool, op) else {
            let ops = ops_of(&self.bodies, tool);
            return if ops.is_empty() {
                ToolResult::Err(format!(
                    "no tool {tool}: work, memory, code, tools, or a rare tool ({})",
                    RARE.join(", ")
                ))
            } else {
                let names: Vec<&str> = ops.iter().map(|(o, _)| *o).collect();
                ToolResult::Err(format!(
                    "{tool} has no op {op}; its ops are {}",
                    names.join(", ")
                ))
            };
        };
        match body_of(&self.bodies, row) {
            Some(body) => ok(format!(
                "{} op={}: {}\nargs: {}",
                row.tool,
                row.op,
                body.description(),
                body.input_schema()
            )),
            None => ToolResult::Err(format!(
                "{} is in the {} tier; this caller has the {} tier",
                row.served_as(),
                table::tier_word(row.tier),
                table::tier_word(Some(self.tier))
            )),
        }
    }

    fn list(&self) -> ToolResult {
        let rare = self.rare();
        if rare.is_empty() {
            return ok("no rare tool here");
        }
        let loaded = self.loader.loaded();
        let lines: Vec<String> = rare
            .iter()
            .map(|(tool, ops)| {
                let state = if loaded.contains(*tool) {
                    "listed"
                } else {
                    "not listed: tools op=load"
                };
                format!("{tool}: {} ({state})", ops.join(", "))
            })
            .collect();
        ok(lines.join("\n"))
    }
}

/// The body of ROW in BODIES.
fn body_of<'a>(bodies: &'a Bodies, row: &ToolRow) -> Option<&'a dyn Tool<Ctx>> {
    bodies.iter().find(|b| b.name() == row.name).map(|b| &**b)
}

/// The ops of TOOL that BODIES have, with the index of each body, in table order.
fn ops_of(bodies: &Bodies, tool: &str) -> Vec<(&'static str, usize)> {
    table::TOOL_TABLE
        .iter()
        .filter(|r| r.tool == tool && !r.op.is_empty() && r.name != tool)
        .filter_map(|r| {
            bodies
                .iter()
                .position(|b| b.name() == r.name)
                .map(|i| (r.op, i))
        })
        .collect()
}

impl Tool<Ctx> for ToolsTool {
    fn name(&self) -> &str {
        "tools"
    }

    fn description(&self) -> &str {
        "Help for the tools: op help (the arguments of an op), list (the rare tools), load (list a rare tool)."
    }

    fn input_schema(&self) -> Value {
        schema_of(&TOOLS_OPS)
    }

    fn check(&self, args: &Value) -> Result<(), ArgsError> {
        let (op, args) = parts(args)?;
        let err = |path: &str, message: &str| ArgsError {
            path: path.to_string(),
            message: message.to_string(),
        };
        match op {
            "help" if args.get("tool").and_then(Value::as_str).is_none() => {
                Err(err("args.tool", "the tool to explain"))
            }
            "load"
                if args
                    .get("tool")
                    .and_then(Value::as_str)
                    .is_none_or(|t| !RARE.contains(&t)) =>
            {
                Err(err("args.tool", &format!("one of {}", RARE.join(", "))))
            }
            "help" | "list" | "load" => Ok(()),
            _ => Err(err("op", &format!("one of {}", TOOLS_OPS.join(", ")))),
        }
    }

    fn call<'a>(&'a self, _ctx: &'a Ctx, args: Value) -> BoxFuture<'a, ToolResult> {
        Box::pin(async move {
            let (op, args) = match parts(&args) {
                Ok(p) => p,
                Err(e) => return ToolResult::Err(e.to_string()),
            };
            if let Err(e) = self.check(&json!({"op": op, "args": args})) {
                return ToolResult::Err(e.to_string());
            }
            match op {
                "help" => self.help(&args),
                "list" => self.list(),
                _ => {
                    let tool = args["tool"].as_str().unwrap_or_default();
                    let Some((_, ops)) = self.rare().into_iter().find(|(t, _)| *t == tool) else {
                        return ToolResult::Err(format!(
                            "{tool} has no ops for this caller (its tier is {})",
                            table::tier_word(Some(self.tier))
                        ));
                    };
                    let said = if self.loader.load(tool) {
                        "is listed now (the tool list changed)"
                    } else {
                        "was listed already"
                    };
                    ok(format!("{tool} {said}: op {}", ops.join(", ")))
                }
            }
        })
    }
}

/// BODIES (the tools a caller of TIER may use) as the list the caller sees: a facade for each tool of ops, the rare ones
/// only when LOADER names them, the tools without an op as they are, and `tools`.
pub fn fold(bodies: Bodies, tier: ToolTier, loader: &Arc<Loader>) -> Bodies {
    let loaded = loader.loaded();
    let mut out: Vec<Box<dyn Tool<Ctx>>> = Vec::new();
    let mut done: Vec<&'static str> = Vec::new();
    for (i, body) in bodies.iter().enumerate() {
        let Some(row) = table::row_of(body.name()) else {
            // not a table tool (the hub's `before_tool`): as it is
            out.push(Box::new(Shared {
                bodies: bodies.clone(),
                at: i,
            }));
            continue;
        };
        if row.op.is_empty() || row.tool == row.name {
            out.push(Box::new(Shared {
                bodies: bodies.clone(),
                at: i,
            }));
            continue;
        }
        if done.contains(&row.tool) || (RARE.contains(&row.tool) && !loaded.contains(row.tool)) {
            continue;
        }
        done.push(row.tool);
        out.push(Box::new(Facade {
            tool: row.tool,
            tier,
            bodies: bodies.clone(),
            ops: ops_of(&bodies, row.tool),
        }));
    }
    out.push(Box::new(ToolsTool {
        tier,
        bodies,
        loader: loader.clone(),
    }));
    out.into()
}

/// A body of the list as one tool of the folded list: it stays what it is.
struct Shared {
    bodies: Bodies,
    at: usize,
}

impl Tool<Ctx> for Shared {
    fn name(&self) -> &str {
        self.bodies[self.at].name()
    }

    fn description(&self) -> &str {
        self.bodies[self.at].description()
    }

    fn input_schema(&self) -> Value {
        self.bodies[self.at].input_schema()
    }

    fn output_schema(&self) -> Option<Value> {
        self.bodies[self.at].output_schema()
    }

    fn check(&self, args: &Value) -> Result<(), ArgsError> {
        self.bodies[self.at].check(args)
    }

    fn call<'a>(&'a self, ctx: &'a Ctx, args: Value) -> BoxFuture<'a, ToolResult> {
        self.bodies[self.at].call(ctx, args)
    }
}

#[cfg(test)]
mod tests;
