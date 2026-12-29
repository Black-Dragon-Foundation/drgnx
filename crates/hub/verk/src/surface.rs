//! The one owner of what a caller is served: [`Surface::of`] is a pure function of a [`Caller`] and the table
//! ([`super::table::TOOL_TABLE`]). The tool list, the answer to a call, the words of a refusal, a hook's text and the
//! guide's tables all read it; nothing else decides which tool or op a caller has.
//!
//! The surface is computed at each request from the caller's state as it is then (fresh over cached): the state has one
//! writer each (the session table's flags, the connection's [`Loaded`] set), and a surface is never stored.
//!
//! A refusal is one type ([`Refusal`]) with one text and one wire shape: a tool result with `isError`, never a protocol
//! error for a name the table knows.

use mimir::{Code, Fail, Tool};
use std::collections::BTreeSet;
use std::fmt;
use std::sync::Mutex;

use super::table::{self, Writes};
use super::{Ctx, ToolSets, ToolTier};
use norn::matrix::Role;
use runstav::methods::mcp::{SurfaceAnswer, SurfaceKind, SurfaceParams, SurfaceTool};

/// The tools an agent lists only after it loads them.
pub const RARE: [&str; 4] = ["queue", "lane", "debug", "conflict"];

/// The ops of the tool `tools`.
pub const TOOLS_OPS: [&str; 3] = ["help", "list", "load"];

/// The ops of the bridge's own tool `hub` (the hub never serves it: the bridge answers it from the control socket).
pub const HUB_OPS: [&str; 2] = ["stacks", "status"];

/// What kind of caller it is: it decides where the tools come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A session the hub started: its tools follow its role and its sets.
    Hub,
    /// An outside agent the user bound to a project: its tools follow the tier of its bridge.
    Bound,
    /// An outside agent no one bound: the core tools.
    Unbound,
}

/// The rare tools one connection loaded. `tools op=load` is the one writer.
#[derive(Debug, Default)]
pub struct Loaded(Mutex<BTreeSet<String>>);

impl Loaded {
    /// The rare tools loaded so far.
    pub fn now(&self) -> BTreeSet<String> {
        saman::lock(&self.0).clone()
    }

    /// TOOL is loaded; whether it was new.
    pub fn add(&self, tool: &str) -> bool {
        saman::lock(&self.0).insert(tool.to_owned())
    }
}

/// A caller as plain data: everything that changes what it is served, and nothing else.
#[derive(Clone, Debug, PartialEq)]
pub struct Caller {
    pub kind: Kind,
    /// A hub session's role (its own tools follow it); an outside agent's is `Worker` here (its role changes what a call
    /// may do, never the list).
    pub role: Role,
    /// A bound outside agent's tier.
    pub tier: ToolTier,
    /// A hub session: the tracker tools are on.
    pub tracker: bool,
    /// The project has something to debug.
    pub debug: bool,
    /// A bound outside agent whose binding is a manager's while the setting `agents.outside-manager` is on: it is served
    /// the manager's nine tools (Task 32). The hub makes it from the binding and the setting, and tells the bridge when
    /// either changes.
    pub manager: bool,
    /// The rare tools the caller loaded.
    pub loaded: BTreeSet<String>,
}

impl Caller {
    /// A hub session of ROLE with the tracker tools as SETS say.
    pub fn hub(role: Role, sets: ToolSets) -> Caller {
        Caller {
            kind: Kind::Hub,
            role,
            tier: ToolTier::Full,
            tracker: sets.tracker,
            debug: sets.debug,
            manager: false,
            loaded: BTreeSet::new(),
        }
    }

    /// A bound outside agent at TIER.
    pub fn bound(tier: ToolTier, debug: bool) -> Caller {
        Caller {
            kind: Kind::Bound,
            role: Role::Worker,
            tier,
            tracker: true,
            debug,
            manager: false,
            loaded: BTreeSet::new(),
        }
    }

    /// An outside agent no one bound.
    pub fn unbound() -> Caller {
        Caller {
            kind: Kind::Unbound,
            role: Role::Worker,
            tier: ToolTier::Core,
            tracker: true,
            debug: false,
            manager: false,
            loaded: BTreeSet::new(),
        }
    }

    /// This caller served the manager's nine tools (or not): a bound outside manager with the setting on.
    pub fn with_manager(mut self, manager: bool) -> Caller {
        self.manager = manager;
        self
    }

    /// This caller with LOADED as its loaded rare tools.
    pub fn with_loaded(mut self, loaded: BTreeSet<String>) -> Caller {
        self.loaded = loaded;
        self
    }
}

/// One op of a served tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpSpec {
    pub op: &'static str,
    /// The body that runs it.
    pub body: &'static str,
    pub writes: Writes,
    /// The row's verb and its arguments ([`super::table::ToolRow::verb`]).
    pub verb: &'static str,
    pub args: &'static [&'static str],
}

/// One tool of the surface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolSpec {
    pub name: String,
    /// The tool is in the list now (a rare tool is served from the start but listed once loaded).
    pub listed: bool,
    /// The ops it has now; none for a tool that is its own body (a hub-only tool).
    pub ops: Vec<OpSpec>,
}

/// Why a call is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Why {
    /// The surface has no such tool.
    NoSuchTool,
    /// The tool has no such op.
    NoSuchOp,
    /// The op is in another tier (`None`: hub sessions only).
    Tier(Option<ToolTier>),
    /// The table has it and the caller's tier too, but this caller is not served it now (a rare tool not loaded, the
    /// debugger of a folder with nothing to debug, the tracker tools of a session that turned them off).
    NotServedNow,
    /// One of the manager's nine tools, asked of an outside bridge that is not served them: they are for a bridge bound as
    /// a manager while the setting `agents.outside-manager` is on.
    ManagerOnly,
}

/// A call the surface refuses: the one type of every refusal, with one text and one wire shape (a tool result with
/// `isError` and the `_meta` of [`Refusal::fail`]); never a protocol error for a name the table knows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub tool: String,
    pub op: String,
    pub why: Why,
    /// What to call instead, or the words to find it.
    pub use_instead: Option<String>,
    /// The caller's own tier, for the words of a tier refusal.
    pub tier: ToolTier,
}

impl Refusal {
    /// The call as the caller wrote it (`work op=plan_write`).
    pub fn call(&self) -> String {
        call_text(&self.tool, &self.op)
    }

    /// The code of the refusal's error.
    pub fn code(&self) -> Code {
        match self.why {
            Why::NoSuchTool | Why::NoSuchOp => Code::NotFound,
            Why::Tier(_) | Why::NotServedNow => Code::Refused,
            Why::ManagerOnly => Code::NeedsUser,
        }
    }

    /// The refusal as a tool's error.
    pub fn fail(&self) -> Fail {
        Fail {
            code: self.code(),
            path: None,
            message: self.to_string(),
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let call = self.call();
        let instead = self.use_instead.as_deref().unwrap_or_default();
        match &self.why {
            Why::NoSuchTool => write!(f, "{call}: no such tool; the tools are {instead}"),
            Why::NoSuchOp => write!(
                f,
                "{call}: {} has no op {}; its ops are {instead}",
                self.tool, self.op
            ),
            Why::Tier(None) => write!(
                f,
                "{call} is for hub sessions only: it is not served to an outside agent"
            ),
            Why::ManagerOnly => write!(
                f,
                "{call} is for an outside agent bound as a manager, while the setting agents.outside-manager is on"
            ),
            Why::Tier(t) => write!(
                f,
                "{} is in the {} tier; this bridge serves the {} tier (`drgnx outside bind`, `mcp-bridge --tier`)",
                if self.op.is_empty() {
                    &self.tool
                } else {
                    &self.op
                },
                table::tier_word(*t),
                table::tier_word(Some(self.tier)),
            ),
            Why::NotServedNow if instead.is_empty() => {
                write!(f, "{call} is not served to this caller now")
            }
            Why::NotServedNow => write!(
                f,
                "{call} is not served to this caller now; call {instead} first"
            ),
        }
    }
}

/// What a call resolves to: the body that runs it and its rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resolved {
    pub body: &'static str,
    pub writes: Writes,
    pub verb: &'static str,
    pub args: &'static [&'static str],
}

/// What a caller is served now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Surface {
    kind: Kind,
    tier: ToolTier,
    tools: Vec<ToolSpec>,
}

/// The bodies a caller's surface is made of: a hub session's follow its role and sets, a bound outside agent's its tier
/// and whether its project has something to debug, an unbound one's are the core tools.
pub fn bodies_for(caller: &Caller) -> Vec<Box<dyn Tool<Ctx>>> {
    match caller.kind {
        Kind::Hub => super::session_tools(
            ToolSets {
                tracker: caller.tracker,
                debug: caller.debug,
            },
            caller.role,
        ),
        Kind::Bound => {
            let mut all = super::outside_tools_at(caller.tier, caller.debug);
            if caller.manager {
                all.extend(super::manager_tools());
            }
            all
        }
        Kind::Unbound => super::tools(),
    }
}

/// A tool of `tools`' or `hub`'s kind: ops with no table row, run by the tool itself.
fn own_tool(name: &str, ops: &[&'static str]) -> ToolSpec {
    ToolSpec {
        name: name.to_owned(),
        listed: true,
        ops: ops
            .iter()
            .map(|op| OpSpec {
                op,
                body: if name == "hub" { "hub" } else { "tools" },
                writes: Writes::None,
                verb: "",
                args: &[],
            })
            .collect(),
    }
}

impl Surface {
    /// The surface of CALLER.
    pub fn of(caller: &Caller) -> Surface {
        let names: Vec<String> = bodies_for(caller)
            .iter()
            .map(|b| b.name().to_owned())
            .collect();
        Surface::over(caller, names.iter().map(String::as_str))
    }

    /// The surface of CALLER over the bodies named NAMES (a hub wraps the bodies; their names stay).
    pub fn over<'a>(caller: &Caller, names: impl IntoIterator<Item = &'a str>) -> Surface {
        let names: BTreeSet<&str> = names.into_iter().collect();
        let mut tools: Vec<ToolSpec> = Vec::new();
        for row in table::TOOL_TABLE.iter().filter(|r| names.contains(r.name)) {
            let at = match tools.iter().position(|t| t.name == row.tool) {
                Some(at) => at,
                None => {
                    tools.push(ToolSpec {
                        name: row.tool.to_owned(),
                        listed: !RARE.contains(&row.tool) || caller.loaded.contains(row.tool),
                        ops: Vec::new(),
                    });
                    tools.len() - 1
                }
            };
            if !row.op.is_empty() {
                tools[at].ops.push(OpSpec {
                    op: row.op,
                    body: row.name,
                    writes: row.writes,
                    verb: row.verb,
                    args: row.args,
                });
            }
        }
        // a body the table has no row for (the hub's `before_tool`) is a tool of its own
        for name in &names {
            if table::row_of(name).is_none() {
                tools.push(ToolSpec {
                    name: (*name).to_owned(),
                    listed: true,
                    ops: Vec::new(),
                });
            }
        }
        if caller.kind != Kind::Hub {
            tools.push(own_tool("hub", &HUB_OPS));
        }
        tools.push(own_tool("tools", &TOOLS_OPS));
        Surface {
            kind: caller.kind,
            tier: caller.tier,
            tools,
        }
    }

    /// The refusal of the call NAME with OP, when the table knows NAME and this surface does not serve the call; none
    /// when the call may go on to its tool (the tool checks its own arguments), or when no table tool has that name (the
    /// server's own "unknown tool" answers it). The one place a call is refused before a tool sees it.
    pub fn refuse(&self, name: &str, op: &str) -> Option<Refusal> {
        let known = table::TOOL_TABLE.iter().any(|r| r.tool == name);
        if !known {
            return None;
        }
        let own_body = |spec: &ToolSpec| spec.ops.iter().all(|o| o.body == name);
        match self.tool(name) {
            // every listed tool answers `op=help` itself
            Some(spec) if spec.listed && (own_body(spec) || op == HELP) => None,
            Some(spec) if spec.listed => self.resolve(name, op).err(),
            None if table::TOOL_TABLE
                .iter()
                .any(|r| r.tool == name && r.op.is_empty()) =>
            {
                // a hub-only tool this caller does not have
                Some(Refusal {
                    tool: name.to_owned(),
                    op: String::new(),
                    why: if self.kind == Kind::Hub {
                        Why::NotServedNow
                    } else if super::MANAGER_TOOLS.contains(&name) {
                        Why::ManagerOnly
                    } else {
                        Why::Tier(None)
                    },
                    use_instead: None,
                    tier: self.tier,
                })
            }
            _ => self.resolve(name, op).err(),
        }
    }

    /// The tier of the caller this is the surface of.
    pub fn tier(&self) -> ToolTier {
        self.tier
    }

    /// Every tool, listed or not, in table order.
    pub fn tools(&self) -> &[ToolSpec] {
        &self.tools
    }

    /// The tools in the list now, in table order.
    pub fn listed(&self) -> Vec<&ToolSpec> {
        self.tools.iter().filter(|t| t.listed).collect()
    }

    /// The tool NAME, if the surface serves it.
    pub fn tool(&self, name: &str) -> Option<&ToolSpec> {
        self.tools.iter().find(|t| t.name == name)
    }

    /// The body and rule of the call TOOL OP, or the refusal.
    pub fn resolve(&self, tool: &str, op: &str) -> Result<Resolved, Refusal> {
        let refuse = |why: Why, use_instead: Option<String>| Refusal {
            tool: tool.to_owned(),
            op: op.to_owned(),
            why,
            use_instead,
            tier: self.tier,
        };
        let served = self.tool(tool);
        if let Some(spec) = served
            && spec.listed
            && let Some(o) = spec.ops.iter().find(|o| o.op == op)
        {
            return Ok(Resolved {
                body: o.body,
                writes: o.writes,
                verb: o.verb,
                args: o.args,
            });
        }
        // an op the table has: the tier it is in, or this caller's state
        if let Some(row) = table::op_row(tool, op) {
            let above = self.kind != Kind::Hub
                && match row.tier {
                    None => true,
                    Some(t) => !table::at_most(t, self.tier),
                };
            if above {
                return Err(refuse(Why::Tier(row.tier), None));
            }
            let load = RARE
                .contains(&tool)
                .then(|| format!("{} args.tool={tool}", call_text("tools", "load")));
            return Err(refuse(Why::NotServedNow, load));
        }
        let ops_of = |name: &str| -> String {
            match self.tool(name).filter(|s| !s.ops.is_empty()) {
                Some(spec) => spec.ops.iter().map(|o| o.op).collect::<Vec<_>>().join(", "),
                None => table::TOOL_TABLE
                    .iter()
                    .filter(|r| r.tool == name && !r.op.is_empty())
                    .map(|r| r.op)
                    .collect::<Vec<_>>()
                    .join(", "),
            }
        };
        if served.is_some() || table::TOOL_TABLE.iter().any(|r| r.tool == tool) {
            return Err(refuse(Why::NoSuchOp, Some(ops_of(tool))));
        }
        let tools: Vec<&str> = self.listed().iter().map(|t| t.name.as_str()).collect();
        Err(refuse(Why::NoSuchTool, Some(tools.join(", "))))
    }
}

/// The op that every tool answers with the arguments of its ops; it has no row in the table.
pub(crate) const HELP: &str = "help";

/// The answer of the wire method `tools/surface`: the surface of the caller P describes, computed now.
pub fn answer(p: &SurfaceParams) -> SurfaceAnswer {
    let loaded: BTreeSet<String> = p.loaded.iter().cloned().collect();
    let tracker = p.tracker.unwrap_or(true);
    let role = p.role.unwrap_or(Role::Worker);
    let caller = match p.kind {
        SurfaceKind::Hub => Caller::hub(
            role,
            ToolSets {
                tracker,
                debug: p.debug,
            },
        ),
        // a bound bridge's role is its list's only for the manager's nine (the setting being on)
        SurfaceKind::Bound => Caller::bound(p.tier.unwrap_or_default(), p.debug)
            .with_manager(p.role == Some(Role::Manager)),
        SurfaceKind::Unbound => Caller::unbound(),
    }
    .with_loaded(loaded);
    let surface = Surface::of(&caller);
    SurfaceAnswer {
        tools: surface
            .tools()
            .iter()
            .map(|t| SurfaceTool {
                name: t.name.clone(),
                listed: t.listed,
                ops: t.ops.iter().map(|o| o.op.to_owned()).collect(),
            })
            .collect(),
    }
}

/// How an agent writes the call of the tool body BODY (a name of the table), as every surface serves it: a text of
/// drgnx names a tool by this, never by the body's name. A name the table has no row for is its own.
pub fn call_of(body: &str) -> String {
    table::row_of(body).map_or_else(|| body.to_owned(), |r| call_text(r.tool, r.op))
}

/// How an agent writes the call TOOL OP: `work op=plan_write`; no op: the tool's name. The grammar is
/// [`runstav::call`]'s, which the conformance mock reads too.
pub fn call_text(tool: &str, op: &str) -> String {
    runstav::call::call_text(tool, op)
}

#[cfg(test)]
mod tests;
