//! The few tools an agent lists: `work`, `memory` and the rare ones, each a facade over the bodies of its ops, and `tools`,
//! which shows an op's arguments, lists the rare tools and loads one. An agent pays for a tool list in its context, so the
//! hub lists a handful of tools that take `{op, args}` and keeps the schemas of the ops out of it.
//!
//! This file renders and dispatches; it decides nothing. [`render`] turns a [`Surface`] (what the caller is served,
//! [`super::surface`]) and the bodies it runs into the list the caller sees:
//!
//! - a tool of the surface that has ops of several bodies is a facade: an op runs its own body with the arguments
//!   `args`, so the guard, the role check and the hooks of the body are the ones that were (a hub wraps the bodies first);
//! - a tool that is its own body (`code`, the hub-only tools) stays what it is;
//! - a rare tool is not in the list until `tools op=load` named it ([`super::surface::Loaded`], whose one writer is that
//!   op); a call of one that is not listed, an op the caller's tier lacks and every other refusal are the surface's
//!   ([`super::surface::Refusal`]).

use mimir::{ArgsError, BoxFuture, Fail, Tool, ToolResult};
use serde_json::{Value, json};
use std::sync::Arc;

use super::surface::{
    Caller, HELP, Loaded, RARE, Resolved, Surface, TOOLS_OPS, ToolSpec, bodies_for, call_text,
};
use super::{Ctx, help, table};

/// The list of the bodies a facade renders, shared by every facade of one list.
pub type Bodies = Arc<[Box<dyn Tool<Ctx>>]>;

/// A call's answer: TEXT.
fn ok(text: impl Into<String>) -> ToolResult {
    ToolResult::Ok {
        text: text.into(),
        structured: None,
    }
}

/// A success of the tool TOOL carries its mark in `_meta` ([`table::RESULT_META`]), so a gateway or a client knows which
/// old results it may clear. An error stays as it is (the client keeps an error to learn from).
pub(crate) fn marked(tool: &str, r: ToolResult) -> ToolResult {
    let mark = json!({ (table::RESULT_META): table::result_mark(tool).word() });
    match r {
        ToolResult::Ok { text, structured } => ToolResult::Rich {
            text,
            structured,
            content: Vec::new(),
            meta: Some(mark),
        },
        ToolResult::Rich {
            text,
            structured,
            content,
            meta,
        } => {
            let meta = match meta {
                Some(Value::Object(mut m)) => {
                    m.extend(mark.as_object().cloned().unwrap_or_default());
                    Value::Object(m)
                }
                _ => mark,
            };
            ToolResult::Rich {
                text,
                structured,
                content,
                meta: Some(meta),
            }
        }
        other => other,
    }
}

/// What a facade says of itself in a tool list: at most 160 bytes.
fn description_of(tool: &str) -> &'static str {
    match tool {
        "work" => {
            "Tasks, plans, records, the loop, notes, asks and reports. op names the step; op=help shows its args."
        }
        "memory" => {
            "Project memory and research: recall, write, forget. op names the step; op=help shows its args."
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
        return Err(err(k, "unknown key: a call is {op, args}".into()));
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

/// The body NAME of BODIES.
fn body_named<'a>(bodies: &'a Bodies, name: &str) -> Option<&'a dyn Tool<Ctx>> {
    bodies.iter().find(|b| b.name() == name).map(|b| &**b)
}

/// One tool of ops: it runs the body of the op the surface resolves.
struct Facade {
    tool: String,
    ops: Vec<&'static str>,
    surface: Arc<Surface>,
    bodies: Bodies,
}

impl Facade {
    /// The body of OP, or why there is none (the surface's refusal).
    fn body(&self, op: &str) -> Result<(&dyn Tool<Ctx>, Resolved), ArgsError> {
        let refuse = |message: String| ArgsError {
            path: "op".into(),
            message,
        };
        let resolved = self
            .surface
            .resolve(&self.tool, op)
            .map_err(|e| refuse(e.to_string()))?;
        let body = body_named(&self.bodies, resolved.body)
            .ok_or_else(|| refuse(format!("{} has no body", call_text(&self.tool, op))))?;
        Ok((body, resolved))
    }

    /// Each op this caller is served, with its arguments.
    fn help(&self) -> ToolResult {
        let mut lines = vec![format!(
            "{}: {{op, args}}; `*` marks a required argument.",
            self.tool
        )];
        for op in &self.ops {
            match self.body(op) {
                Ok((body, resolved)) => {
                    lines.push(help::line(op, resolved.writes, &op_schema(body, &resolved)))
                }
                Err(e) => return ToolResult::Err(e.into()),
            }
        }
        ok(lines.join("\n"))
    }
}

/// True when the table has ops of the tool TOOL and none of them writes.
fn reads_only(tool: &str) -> bool {
    let mut rows = table::TOOL_TABLE
        .iter()
        .filter(|r| r.tool == tool)
        .peekable();
    rows.peek().is_some() && rows.all(|r| r.writes == table::Writes::None)
}

/// The arguments the body of the op gets for ARGS: with a verb, only the keys the op takes, and the verb as the body's
/// own `op`.
fn body_args(op: &str, resolved: &Resolved, mut args: Value) -> Result<Value, ArgsError> {
    if resolved.verb.is_empty() {
        return Ok(args);
    }
    if let Some(object) = args.as_object_mut() {
        let keys: Vec<&str> = resolved
            .args
            .iter()
            .map(|a| a.trim_end_matches('*'))
            .collect();
        if let Some(key) = object.keys().find(|k| !keys.contains(&k.as_str())) {
            return Err(ArgsError {
                path: format!("args.{key}"),
                message: format!("unknown key: op={op} takes {}", keys.join(", ")),
            });
        }
        object.insert("op".into(), json!(resolved.verb));
    }
    Ok(args)
}

/// The schema of the arguments of one op: the body's, or with a verb the part of it the op takes.
fn op_schema(body: &dyn Tool<Ctx>, resolved: &Resolved) -> Value {
    let mut schema = body.input_schema();
    if resolved.verb.is_empty() {
        return schema;
    }
    let mut properties = serde_json::Map::new();
    let mut required = Vec::new();
    for arg in resolved.args {
        let key = arg.trim_end_matches('*');
        if key != *arg {
            required.push(json!(key));
        }
        properties.insert(key.to_owned(), schema["properties"][key].clone());
    }
    schema["properties"] = Value::Object(properties);
    schema["required"] = Value::Array(required);
    schema
}

/// `op=help` takes no argument.
fn no_args(args: &Value) -> Result<(), ArgsError> {
    match args.as_object().and_then(|a| a.keys().next()) {
        None => Ok(()),
        Some(key) => Err(ArgsError {
            path: format!("args.{key}"),
            message: "unknown key: op=help takes no args".into(),
        }),
    }
}

impl Tool<Ctx> for Facade {
    fn name(&self) -> &str {
        &self.tool
    }

    fn read_only(&self) -> bool {
        reads_only(&self.tool)
    }

    fn description(&self) -> &str {
        description_of(&self.tool)
    }

    fn input_schema(&self) -> Value {
        let mut ops = self.ops.clone();
        ops.push(HELP);
        schema_of(&ops)
    }

    /// An op may answer with structured content (its own shape): the server passes it only for a tool that has an
    /// output schema, so a facade has the open one.
    fn output_schema(&self) -> Option<Value> {
        Some(json!({"type": "object"}))
    }

    fn check(&self, args: &Value) -> Result<(), ArgsError> {
        let (op, args) = parts(args)?;
        if op == HELP {
            return no_args(&args);
        }
        let (body, resolved) = self.body(op)?;
        let args = body_args(op, &resolved, args)?;
        body.check(&args).map_err(|e| ArgsError {
            path: format!("args.{}", e.path),
            message: e.message,
        })
    }

    fn call<'a>(&'a self, ctx: &'a Ctx, args: Value) -> BoxFuture<'a, ToolResult> {
        Box::pin(async move {
            let (op, args) = match parts(&args) {
                Ok(p) => p,
                Err(e) => return ToolResult::Err(e.into()),
            };
            if op == HELP {
                return marked(&self.tool, with_structure(self.help()));
            }
            let asked = self.body(op).and_then(|(body, resolved)| {
                body_args(op, &resolved, args).map(|args| (body, args))
            });
            match asked {
                Ok((body, args)) => marked(&self.tool, with_structure(body.call(ctx, args).await)),
                Err(e) => ToolResult::Err(e.into()),
            }
        })
    }
}

/// A success of a facade carries structured content, as the output schema it declares says (a client refuses a success
/// without it): an op that answers text only gets `{"text": TEXT}`.
fn with_structure(r: ToolResult) -> ToolResult {
    match r {
        ToolResult::Ok {
            text,
            structured: None,
        } => ToolResult::Ok {
            structured: Some(json!({ "text": text })),
            text,
        },
        ToolResult::Rich {
            text,
            structured: None,
            content,
            meta,
        } => ToolResult::Rich {
            structured: Some(json!({ "text": text })),
            text,
            content,
            meta,
        },
        other => other,
    }
}

/// The tool `tools`: `help` (the arguments of an op), `list` (the rare tools) and `load` (list one of them).
struct ToolsTool {
    surface: Arc<Surface>,
    bodies: Bodies,
    loaded: Arc<Loaded>,
}

impl ToolsTool {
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
            let ops: Vec<&str> = self
                .surface
                .tool("code")
                .map(|t| t.ops.iter().map(|o| o.op).collect())
                .unwrap_or_default();
            return ok(format!(
                "code: op {}; args are the arguments of that question (a `query`, a `path`, a `name`; `worktree` names a worktree).",
                ops.join(", ")
            ));
        }
        let resolved = match self.surface.resolve(tool, op) {
            Ok(r) => r,
            Err(e) => return ToolResult::Err(e.fail()),
        };
        match body_named(&self.bodies, resolved.body) {
            Some(body) => ok(format!(
                "{}: {}\nargs: {}",
                call_text(tool, op),
                body.description(),
                op_schema(body, &resolved)
            )),
            None => ToolResult::Err(Fail::failed(format!("{} has no body", call_text(tool, op)))),
        }
    }

    /// The rare tools this caller is served, each with its ops.
    fn list(&self) -> ToolResult {
        let rare: Vec<&ToolSpec> = RARE
            .iter()
            .filter_map(|t| self.surface.tool(t))
            .filter(|t| !t.ops.is_empty())
            .collect();
        if rare.is_empty() {
            return ok("no rare tool here");
        }
        let lines: Vec<String> = rare
            .iter()
            .map(|t| {
                let ops: Vec<&str> = t.ops.iter().map(|o| o.op).collect();
                let state = if t.listed {
                    "listed"
                } else {
                    "not listed: tools op=load"
                };
                format!("{}: {} ({state})", t.name, ops.join(", "))
            })
            .collect();
        ok(lines.join("\n"))
    }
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
        Box::pin(async move { marked("tools", self.answer(&args)) })
    }
}

impl ToolsTool {
    /// The answer of a call of `tools` (no wait in it).
    fn answer(&self, args: &Value) -> ToolResult {
        let (op, args) = match parts(args) {
            Ok(p) => p,
            Err(e) => return ToolResult::Err(e.into()),
        };
        if let Err(e) = self.check(&json!({"op": op, "args": args})) {
            return ToolResult::Err(e.into());
        }
        match op {
            "help" => self.help(&args),
            "list" => self.list(),
            _ => {
                let tool = args["tool"].as_str().unwrap_or_default();
                let Some(spec) = self.surface.tool(tool).filter(|t| !t.ops.is_empty()) else {
                    return ToolResult::Err(Fail::refused(format!(
                        "{tool} has no ops for this caller (its tier is {})",
                        table::tier_word(Some(self.surface_tier()))
                    )));
                };
                let ops: Vec<&str> = spec.ops.iter().map(|o| o.op).collect();
                let said = if self.loaded.add(tool) {
                    "is listed now (the tool list changed)"
                } else {
                    "was listed already"
                };
                ok(format!("{tool} {said}: op {}", ops.join(", ")))
            }
        }
    }

    fn surface_tier(&self) -> super::ToolTier {
        self.surface.tier()
    }
}

/// The list a caller sees: the tools of SURFACE that are listed, each rendered over BODIES (the bodies the caller may
/// run, wrapped as the hub wraps them), and `tools`. The hub-only and unrowed tools stay what they are, and the bridge's
/// own `hub` tool is not the hub's to render.
pub fn render(surface: &Arc<Surface>, bodies: Bodies, loaded: &Arc<Loaded>) -> Bodies {
    let mut out: Vec<Box<dyn Tool<Ctx>>> = Vec::new();
    for spec in surface.listed() {
        match spec.name.as_str() {
            "tools" => out.push(Box::new(ToolsTool {
                surface: surface.clone(),
                bodies: bodies.clone(),
                loaded: loaded.clone(),
            })),
            "hub" => {}
            name if spec.ops.iter().all(|o| o.body == name) => {
                // a tool that is its own body (`code`, a hub-only tool, the hub's `before_tool`)
                if let Some(at) = bodies.iter().position(|b| b.name() == name) {
                    out.push(Box::new(Shared {
                        bodies: bodies.clone(),
                        at,
                    }));
                }
            }
            name => out.push(Box::new(Facade {
                tool: name.to_owned(),
                ops: spec.ops.iter().map(|o| o.op).collect(),
                surface: surface.clone(),
                bodies: bodies.clone(),
            })),
        }
    }
    out.into()
}

/// The list CALLER is served now with its tools LOADED: the bodies of its surface as WRAP makes them (a hub wraps each one
/// in its hooks and adds its own), rendered. Made at each request from the caller's state; never stored.
pub fn list_for(
    caller: &Caller,
    loaded: &Arc<Loaded>,
    wrap: impl FnOnce(Vec<Box<dyn Tool<Ctx>>>) -> Vec<Box<dyn Tool<Ctx>>>,
) -> Bodies {
    let caller = caller.clone().with_loaded(loaded.now());
    let bodies = wrap(bodies_for(&caller));
    let names: Vec<String> = bodies.iter().map(|b| b.name().to_owned()).collect();
    let surface = Arc::new(Surface::over(&caller, names.iter().map(String::as_str)));
    render(&surface, bodies.into(), loaded)
}

/// The tool error of the refusal of the call NAME with ARGS by CALLER (with its tools LOADED), when the surface
/// refuses it: one place, one text, one wire shape. A call with no `op` goes on to the tool, which says what it lacks.
pub fn refusal_for(caller: &Caller, loaded: &Loaded, name: &str, args: &Value) -> Option<Fail> {
    let surface = Surface::of(&caller.clone().with_loaded(loaded.now()));
    let op = args.get("op").and_then(Value::as_str).unwrap_or_default();
    if op.is_empty() && surface.tool(name).is_some_and(|t| t.listed) {
        return None;
    }
    surface.refuse(name, op).map(|e| e.fail())
}

/// A body of the list as one tool of the rendered list: it stays what it is.
struct Shared {
    bodies: Bodies,
    at: usize,
}

impl Tool<Ctx> for Shared {
    fn always_load(&self) -> bool {
        self.bodies[self.at].always_load()
    }

    fn name(&self) -> &str {
        self.bodies[self.at].name()
    }

    fn read_only(&self) -> bool {
        reads_only(self.name())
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
        let body = &self.bodies[self.at];
        Box::pin(async move { marked(body.name(), body.call(ctx, args).await) })
    }
}

#[cfg(test)]
mod tests;
