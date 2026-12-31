//! Grants (Task 10; storage §5.5, §12.2 answers 1–2): only the user makes and revokes them, checked in urdr's write
//! path ([`register`] puts norn's rules into the [`Guard`]: kind `grant` is the user's, and the `hub` actor may
//! write a stored grant (its timer expires and retires them), never make one; `meta` keys `setting:*` need
//! `Class::User`).
//!
//! A grant is an entity of kind `grant` (id `grant:<8 base36>`, no project), `status` its lifecycle's word (`active`,
//! `spent`, `revoked`, `expired`: [`crate::lifecycle::grant`], the one writer of it; an expired grant is retired), `data`
//! `{"who": {"project": N} | {"profile": NAME} | {"session": SID}, "what": {"project": N} | "*" | {"task": N} |
//! "options:global" | "options:project", "access": "read" | "edit-user-tasks" | "options", "names"?: [GLOB],
//! "expires"?: unix seconds}`. An `options` grant (Urdr Task 10b; unified-settings design §13) lets agents write
//! settings history of kind `option` ([`crate::options`]): `what` is always one of the two `options:` forms, and only
//! it carries `names` (globs, `*` only, no `/`). A row that does not parse as one is ignored (it opens nothing).
//!
//! A `matrix` grant ([`create_matrix`]) is the user's yes to a browser row's card, kept so a retry makes no new card:
//! `who` is `{"session": SID}` or `{"plan": ID}` (a plan entity's id; only a matrix grant names a plan), `what`
//! `{"matrix": ACTION, "host"?: "H:P", "target"?: TARGET}` (a host only for `browser.web`, a target, required, only for
//! `browser.private`), and `card` the card it answered. The matrix gate reads them ([`matrix_grants_for`]); they open
//! no store access.
//!
//! A *change* grant ([`create_matrix_change`]) is the user's yes to a bound outside agent's `graph.change` card: `who`
//! `{"session": "ext:…"}`, `what` `{"matrix": "graph.change", "change": {method, record, digest}}` (the one change the
//! card asked about: [`Change`]), `card` and `expires`.  The gate lets one retry of exactly that change through and
//! marks the card spent (`norn::write::cards::matrix_card_spend`), so a grant is used once.

use std::fmt;

use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use urdr::Connection;
use urdr::graph::entity::{self, Changes};
use urdr::graph::guard::{self, Guard};
use urdr::graph::{Class, Tx, WriteError};

use crate::project::base36;
use crate::scope::Caller;

mod rules;
pub(crate) use rules::who_of;
pub use rules::{create_rule, restore_rule, revoke_rule, revoked_rule, rule_of, rules_of};

/// The refusal of a grant write by any class but the user's.
pub const GRANTS_ARE_THE_USERS: &str = "grants are the user's";
/// The refusal of a run (kind `run`) written by any class but the hub's own (`Class::System`).
pub const RUNS_ARE_THE_HUBS: &str = "runs are the hub's";
/// The refusal of a hub setting written by any class but the user's (`graph/settings`, the options an agent asks for).
pub const SETTINGS_ARE_THE_USERS: &str = "settings are the user's";

/// Who a grant is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Who {
    /// A project's entity `n`.
    Project(i64),
    Profile(String),
    Session(String),
    /// Every session of a plan (its entity's id): a matrix grant's only.
    Plan(String),
    /// One agent, by its actor or session id: a `task-write` grant's only.
    Agent(String),
    /// Every outside agent of a kind (`claude`, `codex`, …): a `task-write` grant's only.
    Kind(String),
    /// Every outside agent: a `task-write` grant's only.
    AnyOutside,
}

impl Who {
    /// Whether CALLER is who this names: its project, its profile or its session.  A plan names no caller: a plan's
    /// grant is the matrix gate's, never a store access.
    pub fn matches(&self, caller: &Caller) -> bool {
        match self {
            Who::Project(p) => caller.project == Some(*p),
            Who::Profile(name) => caller.profile.as_deref() == Some(name),
            Who::Session(sid) => caller.session.as_deref() == Some(sid),
            Who::Plan(_) => false,
            Who::Agent(id) => caller.actor == *id || caller.session.as_deref() == Some(id),
            Who::Kind(kind) => {
                caller.class == Class::Ext
                    && [Some(caller.actor.as_str()), caller.session.as_deref()]
                        .into_iter()
                        .flatten()
                        .any(|a| {
                            a.strip_prefix("ext:")
                                .is_some_and(|r| r.split(':').next() == Some(kind.as_str()))
                        })
            }
            Who::AnyOutside => caller.class == Class::Ext,
        }
    }

    /// `project:N`, `profile:NAME`, `session:SID`, `plan:ID`, `agent:ID`, `kind:KIND` or `any-outside`.
    pub fn parse(text: &str) -> Option<Who> {
        if text == "any-outside" {
            return Some(Who::AnyOutside);
        }
        let (kind, rest) = text.split_once(':')?;
        match kind {
            "project" => rest.parse().ok().map(Who::Project),
            "profile" if !rest.is_empty() => Some(Who::Profile(rest.into())),
            "session" if !rest.is_empty() => Some(Who::Session(rest.into())),
            "plan" if !rest.is_empty() => Some(Who::Plan(rest.into())),
            "agent" if !rest.is_empty() => Some(Who::Agent(rest.into())),
            "kind" if !rest.is_empty() => Some(Who::Kind(rest.into())),
            _ => None,
        }
    }

    fn to_json(&self) -> Value {
        match self {
            Who::Project(n) => json!({ "project": n }),
            Who::Profile(name) => json!({ "profile": name }),
            Who::Session(sid) => json!({ "session": sid }),
            Who::Plan(id) => json!({ "plan": id }),
            Who::Agent(id) => json!({ "agent": id }),
            Who::Kind(kind) => json!({ "kind": kind }),
            Who::AnyOutside => json!({ "any": "outside" }),
        }
    }

    fn from_json(v: &Value) -> Option<Who> {
        let o = v.as_object().filter(|o| o.len() == 1)?;
        let (k, v) = o.iter().next()?;
        match k.as_str() {
            "project" => v.as_i64().map(Who::Project),
            "profile" => v.as_str().map(|s| Who::Profile(s.into())),
            "session" => v.as_str().map(|s| Who::Session(s.into())),
            "plan" => v.as_str().map(|s| Who::Plan(s.into())),
            "agent" => v.as_str().map(|s| Who::Agent(s.into())),
            "kind" => v.as_str().map(|s| Who::Kind(s.into())),
            "any" => (v.as_str() == Some("outside")).then_some(Who::AnyOutside),
            _ => None,
        }
    }
}

impl fmt::Display for Who {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Who::Project(n) => write!(f, "project:{n}"),
            Who::Profile(name) => write!(f, "profile:{name}"),
            Who::Session(sid) => write!(f, "session:{sid}"),
            Who::Plan(id) => write!(f, "plan:{id}"),
            Who::Agent(id) => write!(f, "agent:{id}"),
            Who::Kind(kind) => write!(f, "kind:{kind}"),
            Who::AnyOutside => f.write_str("any-outside"),
        }
    }
}

/// One change an outside agent asked to make: the hub method (or tool), the record it names (an id, or the path of a
/// new one) and a digest of its arguments, so a yes covers exactly that call and nothing else.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Change {
    pub method: String,
    pub record: String,
    pub digest: String,
}

impl Change {
    /// METHOD on RECORD with ARGS (their JSON, hashed: SHA-1, hex).
    pub fn of(method: &str, record: &str, args: &impl serde::Serialize) -> Change {
        let bytes = serde_json::to_vec(args).unwrap_or_default();
        let digest = Sha1::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        Change {
            method: method.to_owned(),
            record: record.to_owned(),
            digest,
        }
    }

    fn ok(&self) -> bool {
        let short = |s: &str| !s.is_empty() && s.len() <= 300 && !s.chars().any(char::is_control);
        short(&self.method)
            && self.record.len() <= 300
            && !self.record.chars().any(char::is_control)
            && self.digest.len() == 40
            && self.digest.chars().all(|c| c.is_ascii_hexdigit())
    }
}

/// What it opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum What {
    Project(i64),
    All,
    /// For `EditUserTasks` and `TaskWrite`: one task's `n` (for `TaskWrite`: the task and its descendants).
    Task(i64),
    /// For `TaskWrite`: a plan (its entity's id) and every task under it.
    Plan(String),
    /// For `Options`: the global settings (`settings.toml`).
    OptionsGlobal,
    /// For `Options`: the private and shared settings of the agent's own project.
    OptionsProject,
    /// For `Matrix`: a browser row (its id), with the host a `browser.web` once grant names or the target a
    /// `browser.private` grant names; or `graph.change` with the one change it covers.
    Matrix {
        action: String,
        host: Option<String>,
        target: Option<Value>,
        change: Option<Change>,
    },
    /// For `Rule`: what all agents of a project may run without a question, as `fylgja::rules` writes it (a form
    /// that it does not read is no rule).
    Rule(Value),
}

const OPTIONS_GLOBAL: &str = "options:global";
const OPTIONS_PROJECT: &str = "options:project";

impl What {
    /// `project:N`, `*`, `task:N`, `options:global` or `options:project`.
    pub fn parse(text: &str) -> Option<What> {
        match text {
            "*" => return Some(What::All),
            OPTIONS_GLOBAL => return Some(What::OptionsGlobal),
            OPTIONS_PROJECT => return Some(What::OptionsProject),
            _ => {}
        }
        match text.split_once(':')? {
            ("project", n) => n.parse().ok().map(What::Project),
            ("task", n) => n.parse().ok().map(What::Task),
            ("plan", n) if !n.is_empty() => Some(What::Plan(text.into())),
            _ => None,
        }
    }

    fn to_json(&self) -> Value {
        match self {
            What::Project(n) => json!({ "project": n }),
            What::All => json!("*"),
            What::Task(n) => json!({ "task": n }),
            What::Plan(id) => json!({ "plan": id }),
            What::OptionsGlobal => json!(OPTIONS_GLOBAL),
            What::OptionsProject => json!(OPTIONS_PROJECT),
            What::Matrix {
                action,
                host,
                target,
                change,
            } => {
                let mut o = json!({ "matrix": action });
                if let Some(h) = host {
                    o["host"] = json!(h);
                }
                if let Some(t) = target {
                    o["target"] = t.clone();
                }
                if let Some(c) = change {
                    o["change"] = json!(c);
                }
                o
            }
            What::Rule(rule) => json!({ "rule": rule }),
        }
    }

    fn from_json(v: &Value) -> Option<What> {
        match v.as_str() {
            Some("*") => return Some(What::All),
            Some(OPTIONS_GLOBAL) => return Some(What::OptionsGlobal),
            Some(OPTIONS_PROJECT) => return Some(What::OptionsProject),
            Some(_) => return None,
            None => {}
        }
        if let Some(o) = v.as_object()
            && let Some(action) = o.get("matrix")
        {
            if o.keys()
                .any(|k| !matches!(k.as_str(), "matrix" | "host" | "target" | "change"))
            {
                return None;
            }
            let host = match o.get("host") {
                None | Some(Value::Null) => None,
                Some(h) => Some(h.as_str()?.to_owned()),
            };
            let target = o.get("target").filter(|t| !t.is_null()).cloned();
            let change = match o.get("change") {
                None | Some(Value::Null) => None,
                Some(c) => Some(serde_json::from_value::<Change>(c.clone()).ok()?),
            };
            return Some(What::Matrix {
                action: action.as_str()?.to_owned(),
                host,
                target,
                change,
            });
        }
        let o = v.as_object().filter(|o| o.len() == 1)?;
        let (k, v) = o.iter().next()?;
        match k.as_str() {
            "project" => v.as_i64().map(What::Project),
            "task" => v.as_i64().map(What::Task),
            "plan" => v.as_str().map(|s| What::Plan(s.into())),
            "rule" => v.is_object().then(|| What::Rule(v.clone())),
            _ => None,
        }
    }
}

impl fmt::Display for What {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            What::Project(n) => write!(f, "project:{n}"),
            What::All => f.write_str("*"),
            What::Task(n) => write!(f, "task:{n}"),
            What::Plan(id) => f.write_str(id),
            What::OptionsGlobal => f.write_str(OPTIONS_GLOBAL),
            What::OptionsProject => f.write_str(OPTIONS_PROJECT),
            What::Matrix {
                action,
                host,
                target,
                change,
            } => {
                write!(f, "matrix:{action}")?;
                if let Some(h) = host {
                    write!(f, " host {h}")?;
                }
                if let Some(t) = target {
                    write!(f, " target {t}")?;
                }
                if let Some(c) = change {
                    write!(f, " change {} {}", c.method, c.record)?;
                }
                Ok(())
            }
            What::Rule(_) => f.write_str("a rule"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Read,
    EditUserTasks,
    /// Write settings history (kind `option`) in an `options:` scope.
    Options,
    /// A browser row of the permissions matrix, answered yes ([`create_matrix`]).
    Matrix,
    /// Write tasks under a project, a plan or a task, per operation ([`WRITE_OPS`]; [`create_task_write`]).
    TaskWrite,
    /// Write md files in the folders that hold only records (`agents.record-folders`), for a project or every project.
    EditRecords,
    /// A rule of a project: a kind of command that its agents may run without a question ([`create_rule`]).
    Rule,
}

impl Access {
    /// `read`, `edit-user-tasks`, `options`, `matrix`, `task-write` or `edit-records`.
    pub fn as_str(self) -> &'static str {
        match self {
            Access::Read => "read",
            Access::EditUserTasks => "edit-user-tasks",
            Access::Options => "options",
            Access::Matrix => "matrix",
            Access::TaskWrite => "task-write",
            Access::EditRecords => "edit-records",
            Access::Rule => "rule",
        }
    }

    pub fn parse(text: &str) -> Option<Access> {
        match text {
            "read" => Some(Access::Read),
            "edit-user-tasks" => Some(Access::EditUserTasks),
            "options" => Some(Access::Options),
            "matrix" => Some(Access::Matrix),
            "task-write" => Some(Access::TaskWrite),
            "edit-records" => Some(Access::EditRecords),
            "rule" => Some(Access::Rule),
            _ => None,
        }
    }
}

/// Whether WHAT is one an ACCESS grant opens: the `options:` forms for `Options` only; a task for `EditUserTasks`
/// only; a matrix row for `Matrix` only.
fn fits(access: Access, what: &What) -> bool {
    match what {
        What::OptionsGlobal | What::OptionsProject => access == Access::Options,
        What::Task(_) => matches!(access, Access::EditUserTasks | Access::TaskWrite),
        What::Plan(_) => access == Access::TaskWrite,
        What::Matrix { .. } => access == Access::Matrix,
        What::Rule(_) => access == Access::Rule,
        What::Project(_) => !matches!(access, Access::Options | Access::Matrix | Access::Rule),
        What::All => !matches!(
            access,
            Access::Options | Access::Matrix | Access::TaskWrite | Access::Rule
        ),
    }
}

/// Whether WHO may hold an ACCESS grant: a session or a plan for `Matrix`, and a plan for nothing else.
fn who_fits(access: Access, who: &Who) -> bool {
    match who {
        Who::Plan(_) => access == Access::Matrix,
        Who::Agent(_) | Who::Kind(_) | Who::AnyOutside => {
            matches!(access, Access::TaskWrite | Access::EditRecords)
        }
        Who::Session(_) => access != Access::Rule,
        Who::Project(_) => access != Access::Matrix,
        Who::Profile(_) => !matches!(access, Access::Matrix | Access::Rule),
    }
}

/// The matrix rows a grant may name: the browser rows, whose cards offer a scope.
const MATRIX_ROWS: [&str; 3] = ["browser", "browser.web", "browser.private"];
/// The row a change grant names (an outside agent's change the user said yes to).
const CHANGE_ROW: &str = "graph.change";

/// Whether H is a `host:port` (a name or an address, a port 1 to 65535; a bracketed IPv6 literal too).
fn host_port_ok(h: &str) -> bool {
    h.len() <= 300
        && !h.chars().any(|c| c.is_whitespace() || c.is_control())
        && h.rsplit_once(':').is_some_and(|(host, port)| {
            !host.is_empty() && port.parse::<u16>().is_ok_and(|p| p > 0)
        })
}

/// Whether WHAT is a well-formed matrix grant's: a browser row, a host only for `browser.web` and a target (always)
/// only for `browser.private`; or `graph.change` with its change and nothing else.
fn matrix_what_ok(what: &What) -> bool {
    let What::Matrix {
        action,
        host,
        target,
        change,
    } = what
    else {
        return true;
    };
    if action == CHANGE_ROW {
        return host.is_none() && target.is_none() && change.as_ref().is_some_and(Change::ok);
    }
    change.is_none()
        && MATRIX_ROWS.contains(&action.as_str())
        && host
            .as_deref()
            .is_none_or(|h| action == "browser.web" && host_port_ok(h))
        && (target.is_some() == (action == "browser.private"))
}

/// The operations a `task-write` grant names (`status.<s>` for every status but `parked`, which is the user's own).
pub const WRITE_OPS: [&str; 9] = [
    "create",
    "update.title",
    "update.body",
    "update.acceptance",
    "update.priority",
    "update.labels",
    "note",
    "link",
    "split",
];

/// Whether OP is one a `task-write` grant may name: [`WRITE_OPS`], `claim`, or `status.<s>` for a status but `parked`.
pub fn op_ok(op: &str) -> bool {
    op == "claim"
        || WRITE_OPS.contains(&op)
        || op
            .strip_prefix("status.")
            .is_some_and(|s| s != "parked" && crate::tracker::STATUSES.contains(&s))
}

/// Whether OPS is a `task-write` grant's operation list: 1 to 32, each one [`op_ok`], none twice.
fn ops_ok(ops: &[String]) -> bool {
    !ops.is_empty()
        && ops.len() <= 32
        && ops.iter().all(|o| op_ok(o))
        && ops.iter().enumerate().all(|(i, o)| !ops[..i].contains(o))
}

/// The most names one grant holds, and the longest name glob.
const MAX_NAMES: usize = 64;
const MAX_GLOB: usize = 256;

/// Whether GLOB is a name glob: not empty, no `/`, whitespace or control character (`*` is its only wildcard).
fn glob_ok(glob: &str) -> bool {
    !glob.is_empty()
        && glob.len() <= MAX_GLOB
        && !glob
            .chars()
            .any(|c| c == '/' || c.is_whitespace() || c.is_control())
}

/// Whether NAMES is a grant's name list: 1 to 64 globs.
fn names_ok(names: &[String]) -> bool {
    !names.is_empty() && names.len() <= MAX_NAMES && names.iter().all(|g| glob_ok(g))
}

/// A grant entity.
#[derive(Clone, Debug, PartialEq)]
pub struct Grant {
    pub n: i64,
    pub id: String,
    pub who: Who,
    pub what: What,
    pub access: Access,
    /// An `options` grant's name globs; `None`: every name (the deny-list still holds).
    pub names: Option<Vec<String>>,
    /// A `task-write` grant's operations ([`op_ok`]).
    pub ops: Option<Vec<String>>,
    pub expires: Option<f64>,
    /// Its lifecycle's word: `active`, `spent`, `revoked` (an expired grant is retired, never live).
    pub status: String,
    /// A settings card's "Allow once" ([`create_options_once`]): the card whose change alone it covers.
    pub card: Option<i64>,
}

impl Grant {
    /// `active` and not expired at NOW.
    pub fn active(&self, now: f64) -> bool {
        self.status == "active" && self.expires.is_none_or(|t| t > now)
    }

    /// Whether this grant's `names` cover the setting VAR (every name when it has none).
    pub fn names_match(&self, var: &str) -> bool {
        self.names
            .as_ref()
            .is_none_or(|globs| globs.iter().any(|g| crate::options::glob_match(g, var)))
    }
}

/// Which grants [`list`] answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filter {
    pub who: Option<Who>,
    pub active: Option<bool>,
}

/// Put norn's class rules into GUARD: entities of kind `grant` and `meta` keys `privacy:*` are the user's; entities of kind `option` are the user's, or an agent's under a matching `options` grant
/// ([`crate::options::rule`]).
pub fn register(guard: &mut Guard) {
    guard::register_rule(guard, "grant", rules::grant_rule);
    guard::register(guard, "run", Class::System, RUNS_ARE_THE_HUBS);
    guard::register_rule(guard, "option", crate::options::rule);
    crate::privacy::register(guard);
    crate::write::work::register(guard);
    crate::write::runners::register(guard);
    crate::write::huddles::register(guard);
    crate::write::streams::register(guard);
    crate::write::always::register(guard);
    crate::write::evidence::register(guard);
    crate::bindings::register(guard);
}

/// The grants' version: the highest `updated_tx` of a grant row (0 when none).
pub(crate) fn grants_tx(conn: &Connection) -> Result<i64, urdr::SqliteError> {
    conn.query_row(
        "select coalesce(max(updated_tx), 0) from entity where project is null and kind = 'grant'",
        [],
        |r| r.get(0),
    )
}

/// Whether a grant that holds at NOW lets the project READER read the records of the project OF.
pub fn project_reads(
    conn: &Connection,
    reader: i64,
    of: i64,
    now: f64,
) -> Result<bool, urdr::SqliteError> {
    Ok(live(conn)?
        .iter()
        .any(|g| g.who == Who::Project(reader) && g.what == What::Project(of) && g.active(now)))
}

/// Every grant not retired that parses, by `n`.
pub(crate) fn live(conn: &Connection) -> Result<Vec<Grant>, urdr::SqliteError> {
    let mut stmt = conn.prepare(
        "select n, id, status, data from entity \
         where project is null and kind = 'grant' and retired_tx is null order by n",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, String>(3)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (n, id, status, data) = row?;
        out.extend(parse(n, id, status, &data));
    }
    Ok(out)
}

/// A grant row's columns as a [`Grant`]; `None` when they are not one.
fn parse(n: i64, id: String, status: Option<String>, data: &str) -> Option<Grant> {
    let data: Value = serde_json::from_str(data).ok()?;
    let expires = match data.get("expires") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_f64()?),
    };
    let what = What::from_json(data.get("what")?)?;
    let access = Access::parse(data.get("access")?.as_str()?)?;
    if !fits(access, &what) {
        return None;
    }
    let names = match data.get("names") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let list: Vec<String> = v
                .as_array()?
                .iter()
                .map(|g| g.as_str().map(String::from))
                .collect::<Option<_>>()?;
            if access != Access::Options || !names_ok(&list) {
                return None;
            }
            Some(list)
        }
    };
    let ops = match data.get("ops") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let list: Vec<String> = v
                .as_array()?
                .iter()
                .map(|g| g.as_str().map(String::from))
                .collect::<Option<_>>()?;
            if access != Access::TaskWrite || !ops_ok(&list) {
                return None;
            }
            Some(list)
        }
    };
    if (access == Access::TaskWrite) != ops.is_some() {
        return None;
    }
    let card = match data.get("card") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_i64()?),
    };
    let who = Who::from_json(data.get("who")?)?;
    if !who_fits(access, &who) || !matrix_what_ok(&what) {
        return None;
    }
    Some(Grant {
        n,
        id,
        who,
        what,
        access,
        names,
        ops,
        expires,
        status: status?,
        card,
    })
}

fn refused(text: &str) -> WriteError {
    WriteError::Refused(text.into())
}

/// Whether N is a live entity of KIND.
fn is_live(tx: &Tx<'_>, n: i64, kind: &str) -> Result<bool, WriteError> {
    Ok(entity::by_n(tx.sql(), n)?.is_some_and(|e| e.kind == kind && e.retired_tx.is_none()))
}

/// A new grant (the guard refuses it from any class but `User`). A `read` grant opens a project or `*`; an
/// `edit-user-tasks` grant a task, a project or `*`. The projects and the task must exist, a profile or session
/// name must not be empty, and EXPIRES must lie after the tx's time.
pub fn create(
    tx: &mut Tx<'_>,
    who: Who,
    what: What,
    access: Access,
    expires: Option<f64>,
) -> Result<Grant, WriteError> {
    create_with(tx, who, what, access, Extras::default(), expires)
}

/// A new `options` grant (Urdr Task 10b; the guard refuses it from any class but `User`): WHAT is
/// `OptionsGlobal` or `OptionsProject`; NAMES, when given, 1 to 64 globs (`*` only, no `/`); `None` covers every
/// name the deny-list leaves.
pub fn create_options(
    tx: &mut Tx<'_>,
    who: Who,
    what: What,
    names: Option<Vec<String>>,
    expires: Option<f64>,
) -> Result<Grant, WriteError> {
    let extras = Extras {
        names,
        ..Extras::default()
    };
    create_with(tx, who, what, Access::Options, extras, expires)
}

/// A settings card's "Allow once": an `options` grant of NAME, as [`create_options`], that covers only the tx
/// whose request key is [`crate::options::card_req`] of CARD (the hub's proposal of the card's change), so the
/// agent's own next change, of any value, is not covered while it lives.
pub fn create_options_once(
    tx: &mut Tx<'_>,
    who: Who,
    what: What,
    name: String,
    card: i64,
    expires: Option<f64>,
) -> Result<Grant, WriteError> {
    create_with(
        tx,
        who,
        what,
        Access::Options,
        Extras {
            names: Some(vec![name]),
            card: Some(card),
            ..Extras::default()
        },
        expires,
    )
}

/// What only some grants carry: an `options` grant's names, a `task-write` grant's operations, a card's number.
#[derive(Default)]
struct Extras {
    names: Option<Vec<String>>,
    ops: Option<Vec<String>>,
    card: Option<i64>,
    title: Option<String>,
}

fn create_with(
    tx: &mut Tx<'_>,
    who: Who,
    what: What,
    access: Access,
    extras: Extras,
    expires: Option<f64>,
) -> Result<Grant, WriteError> {
    let Extras {
        names,
        ops,
        card,
        title: said,
    } = extras;
    user_only(tx)?;
    if !fits(access, &what) {
        return Err(refused(match access {
            Access::Read => "a read grant opens a project or every project (*)",
            Access::EditUserTasks => {
                "an edit-user-tasks grant opens a task, a project or every project (*)"
            }
            Access::Options => "an options grant opens options:global or options:project",
            Access::Matrix => "a matrix grant names a matrix row",
            Access::TaskWrite => {
                "a task-write grant opens a project, a plan or a task (and its descendants), never every project"
            }
            Access::EditRecords => "an edit-records grant opens a project or every project (*)",
            Access::Rule => "a rule of a project holds what may run",
        }));
    }
    if !who_fits(access, &who) {
        return Err(refused(
            "a matrix grant is for a session or a plan, and only a matrix grant names a plan; only a task-write grant names an agent, a kind or any-outside",
        ));
    }
    if let Some(list) = &ops {
        if access != Access::TaskWrite || !ops_ok(list) {
            return Err(refused(
                "a task-write grant's operations: create, update.title|body|acceptance|priority|labels, status.<status> (never parked), note, link, split, claim",
            ));
        }
    } else if access == Access::TaskWrite {
        return Err(refused("a task-write grant names its operations"));
    }
    if !matrix_what_ok(&what) {
        return Err(refused(
            "a matrix grant names browser, browser.web (a host:port at most), browser.private (its target) or \
             graph.change (its change)",
        ));
    }
    if let Some(list) = &names
        && (access != Access::Options || !names_ok(list))
    {
        return Err(refused(
            "an options grant's names are 1 to 64 globs (* only, no /, no spaces)",
        ));
    }
    let mut ends: Vec<(i64, &str)> = Vec::new();
    match &who {
        Who::Project(p) => ends.push((*p, "project")),
        Who::Profile(s) | Who::Session(s) => {
            if s.trim().is_empty() {
                return Err(refused("a grant names its profile or session"));
            }
        }
        Who::Plan(id) => {
            if !entity::by_id(tx.sql(), id)?
                .is_some_and(|e| e.kind == "plan" && e.retired_tx.is_none())
            {
                return Err(refused(&format!("no plan {id}")));
            }
        }
        Who::Agent(s) | Who::Kind(s) => {
            if s.trim().is_empty() {
                return Err(refused("a grant names its agent or kind"));
            }
        }
        Who::AnyOutside => {}
    }
    match &what {
        What::Project(p) => ends.push((*p, "project")),
        What::Task(t) => ends.push((*t, "task")),
        What::Plan(id) => {
            if !entity::by_id(tx.sql(), id)?
                .is_some_and(|e| e.kind == "plan" && e.retired_tx.is_none())
            {
                return Err(refused(&format!("no plan {id}")));
            }
        }
        What::All
        | What::OptionsGlobal
        | What::OptionsProject
        | What::Matrix { .. }
        | What::Rule(_) => {}
    }
    for (n, kind) in ends {
        if !is_live(tx, n, kind)? {
            return Err(refused(&format!("no {kind} {n}")));
        }
    }
    if expires.is_some_and(|t| !t.is_finite() || t <= tx.at()) {
        return Err(refused("a grant expires in the future"));
    }
    let mut data = json!({
        "who": who.to_json(),
        "what": what.to_json(),
        "access": access.as_str(),
    });
    if let Some(t) = expires {
        data["expires"] = json!(t);
    }
    if let Some(list) = &names {
        data["names"] = json!(list);
    }
    if let Some(c) = card {
        data["card"] = json!(c);
    }
    if let Some(list) = &ops {
        data["ops"] = json!(list);
    }
    let title = match &names {
        Some(list) => format!("{who} may change settings {what} ({})", list.join(", ")),
        None if access == Access::TaskWrite => format!(
            "{who} may write {what} ({})",
            ops.iter().flatten().cloned().collect::<Vec<_>>().join(", ")
        ),
        None if access == Access::Options => format!("{who} may change settings {what}"),
        None if access == Access::Matrix => format!("{who} may use {what}"),
        None => format!("{who} may {} {what}", access.as_str()),
    };
    let title = said.map_or(title, |said| format!("{who} may run {said}"));
    let mut id = None;
    for attempt in 0..16u32 {
        let seed = format!("{}\0{}\0{data}\0{attempt}", tx.id(), tx.at());
        let digest = Sha1::digest(seed.as_bytes());
        let v = digest
            .iter()
            .take(8)
            .fold(0u64, |v, b| (v << 8) | u64::from(*b));
        let candidate = format!("grant:{}", base36(v, 8));
        if entity::by_id(tx.sql(), &candidate)?.is_none() {
            id = Some(candidate);
            break;
        }
    }
    let id = id.ok_or_else(|| refused("no free grant id"))?;
    let ent = crate::lifecycle::grant::create(tx, id.clone(), title, data)?;
    Ok(Grant {
        n: ent.n,
        id,
        who,
        what,
        access,
        names,
        ops,
        expires,
        status: "active".into(),
        card,
    })
}

/// A new `matrix` grant: the user's yes to card CARD for ACTION (a browser row's id), for WHO (`Session`: once, with
/// EXPIRES, or the session; `Plan`: every session of that plan). HOST (`H:P`) narrows a `browser.web` grant to one
/// host; TARGET is a `browser.private` grant's target (required there). The guard refuses it from any class but
/// `User`.
pub fn create_matrix(
    tx: &mut Tx<'_>,
    who: Who,
    action: &str,
    target: Option<Value>,
    host: Option<String>,
    expires: Option<f64>,
    card: i64,
) -> Result<Grant, WriteError> {
    let what = What::Matrix {
        action: action.to_owned(),
        host,
        target,
        change: None,
    };
    create_with(
        tx,
        who,
        what,
        Access::Matrix,
        Extras {
            card: Some(card),
            ..Extras::default()
        },
        expires,
    )
}

/// A new change grant: the user's yes to card CARD, an outside agent SESSION's `graph.change` Ask about CHANGE, until
/// EXPIRES.  The gate lets one call of exactly CHANGE through and then marks the card spent.  The guard refuses it
/// from any class but `User`.
pub fn create_matrix_change(
    tx: &mut Tx<'_>,
    session: &str,
    change: Change,
    expires: f64,
    card: i64,
) -> Result<Grant, WriteError> {
    let what = What::Matrix {
        action: CHANGE_ROW.to_owned(),
        host: None,
        target: None,
        change: Some(change),
    };
    create_with(
        tx,
        Who::Session(session.to_owned()),
        what,
        Access::Matrix,
        Extras {
            card: Some(card),
            ..Extras::default()
        },
        Some(expires),
    )
}

/// The active, unexpired matrix grants of ACTION at NOW for SESSION or PLAN (a grant to either covers).
pub fn matrix_grants_for(
    conn: &Connection,
    action: &str,
    session: Option<&str>,
    plan: Option<&str>,
    now: f64,
) -> Result<Vec<Grant>, urdr::SqliteError> {
    Ok(live(conn)?
        .into_iter()
        .filter(|g| {
            g.access == Access::Matrix
                && g.active(now)
                && matches!(&g.what, What::Matrix { action: a, .. } if a == action)
                && match &g.who {
                    Who::Session(s) => session == Some(s.as_str()),
                    Who::Plan(p) => plan == Some(p.as_str()),
                    Who::Project(_)
                    | Who::Profile(_)
                    | Who::Agent(_)
                    | Who::Kind(_)
                    | Who::AnyOutside => false,
                }
        })
        .collect())
}

/// Set grant ID `revoked` ([`crate::lifecycle::grant::transition`]); false when there was no active one. Refused for
/// any class but `User`, found or not.
pub fn revoke(tx: &mut Tx<'_>, id: &str) -> Result<bool, WriteError> {
    user_only(tx)?;
    let active = entity::by_id(tx.sql(), id)?.is_some_and(|e| {
        e.kind == "grant" && e.retired_tx.is_none() && e.status.as_deref() == Some("active")
    });
    if !active {
        return Ok(false);
    }
    let caller = crate::lifecycle::caller_of(tx);
    crate::lifecycle::grant::transition(tx, id, crate::lifecycle::grant::Event::Revoke, &caller)?;
    Ok(true)
}

/// Active grant ID covered the one change of CARD it was made for (a settings card's "Allow once"): it is spent
/// ([`crate::lifecycle::grant::transition`]). False when it was no active grant. The user's or the hub's.
pub fn spend(tx: &mut Tx<'_>, id: &str, card: i64) -> Result<bool, WriteError> {
    let active = entity::by_id(tx.sql(), id)?.is_some_and(|e| {
        e.kind == "grant" && e.retired_tx.is_none() && e.status.as_deref() == Some("active")
    });
    if !active {
        return Ok(false);
    }
    let caller = crate::lifecycle::caller_of(tx);
    crate::lifecycle::grant::transition(
        tx,
        id,
        crate::lifecycle::grant::Event::Spend { card },
        &caller,
    )?;
    Ok(true)
}

/// Making, editing and revoking a grant is the user's alone.
fn user_only(tx: &Tx<'_>) -> Result<(), WriteError> {
    if tx.meta().class != Class::User {
        return Err(refused(GRANTS_ARE_THE_USERS));
    }
    Ok(())
}

/// The grants CALLER may see that match FILTER (an agent or ext caller: only grants whose `who` is its own; the
/// others would name other projects and their grants; and never a rule of a project, which only the user reads).
pub fn list(
    conn: &Connection,
    caller: &Caller,
    filter: &Filter,
    now: f64,
) -> Result<Vec<Grant>, urdr::SqliteError> {
    let everything = matches!(caller.class, Class::User | Class::System);
    Ok(live(conn)?
        .into_iter()
        .filter(|g| everything || (g.who.matches(caller) && g.access != Access::Rule))
        .filter(|g| filter.who.as_ref().is_none_or(|w| *w == g.who))
        .filter(|g| filter.active.is_none_or(|a| g.active(now) == a))
        .collect())
}

/// Whether CALLER holds an active `edit-user-tasks` grant for TASK (an entity `n`): one for the task, its project,
/// or `*`. The user always may. Never for a task outside the caller's own project: a grant does not open writes
/// across projects (storage §5.5).
pub fn may_edit_user_task(
    conn: &Connection,
    caller: &Caller,
    task: i64,
    now: f64,
) -> Result<bool, urdr::SqliteError> {
    if caller.class == Class::User {
        return Ok(true);
    }
    let Some(t) = entity::by_n(conn, task)? else {
        return Ok(false);
    };
    if t.kind != "task" || t.retired_tx.is_some() {
        return Ok(false);
    }
    let Some(project) = t.project.filter(|p| caller.project == Some(*p)) else {
        return Ok(false);
    };
    Ok(live(conn)?.iter().any(|g| {
        g.access == Access::EditUserTasks
            && g.active(now)
            && g.who.matches(caller)
            && match g.what {
                What::Task(n) => n == task,
                What::Project(p) => p == project,
                What::All => true,
                What::Plan(_)
                | What::OptionsGlobal
                | What::OptionsProject
                | What::Matrix { .. }
                | What::Rule(_) => false,
            }
    }))
}

/// Whether one of ACTORS (the ids of one caller: its session, `ext:KIND:ID`) holds an active `edit-records` grant for
/// PROJECT (an entity `n`; none for a folder of no project): one for it, or `*`. A grant for an outside agent's id
/// covers that agent whether it is named with or without the last part of its id.
pub fn may_edit_records(
    conn: &Connection,
    actors: &[String],
    project: Option<i64>,
    now: f64,
) -> Result<bool, urdr::SqliteError> {
    let same = |a: &str, id: &str| {
        let longer = |x: &str, y: &str| x.strip_prefix(y).is_some_and(|r| r.starts_with('-'));
        a == id || longer(a, id) || longer(id, a)
    };
    let who = |w: &Who| match w {
        Who::Project(p) => project == Some(*p),
        Who::Session(s) => actors.iter().any(|a| a == s),
        Who::Agent(id) => actors.iter().any(|a| same(a, id)),
        Who::Kind(kind) => actors.iter().any(|a| {
            a.strip_prefix("ext:")
                .is_some_and(|r| r.split(':').next() == Some(kind.as_str()))
        }),
        Who::AnyOutside => actors.iter().any(|a| a.starts_with("ext:")),
        Who::Profile(_) | Who::Plan(_) => false,
    };
    Ok(live(conn)?.iter().any(|g| {
        g.access == Access::EditRecords
            && g.active(now)
            && who(&g.who)
            && match g.what {
                What::Project(p) => project == Some(p),
                What::All => true,
                _ => false,
            }
    }))
}

/// A task-write grant's `where`, as the tasks it reaches: TASK (an entity `n`, in PROJECT) is covered by a project
/// grant for PROJECT, a task grant for it or an ancestor (`parent_of`), or a plan grant for an ancestor plan.
fn covers(
    conn: &Connection,
    what: &What,
    task: i64,
    project: Option<i64>,
) -> Result<bool, urdr::SqliteError> {
    match what {
        What::Project(p) => Ok(project == Some(*p)),
        What::Task(n) => ancestor(conn, task, |e| e.n == *n),
        What::Plan(id) => ancestor(conn, task, |e| e.id == *id),
        What::All
        | What::OptionsGlobal
        | What::OptionsProject
        | What::Matrix { .. }
        | What::Rule(_) => Ok(false),
    }
}

/// Whether TASK or one of its `parent_of` ancestors (the oldest link of each counts) satisfies WANT.
fn ancestor(
    conn: &Connection,
    task: i64,
    want: impl Fn(&entity::Ent) -> bool,
) -> Result<bool, urdr::SqliteError> {
    let (mut at, mut seen) = (task, std::collections::HashSet::new());
    while seen.insert(at) {
        let Some(e) = entity::by_n(conn, at)? else {
            return Ok(false);
        };
        if want(&e) {
            return Ok(true);
        }
        let parent: Option<i64> = crate::tracker::opt(conn.query_row(
            "select src from link where dst = ?1 and kind = 'parent_of' and tx_to = ?2 order by id limit 1",
            (at, urdr::graph::schema::SENTINEL),
            |r| r.get(0),
        ))?;
        match parent {
            Some(p) => at = p,
            None => return Ok(false),
        }
    }
    Ok(false)
}

/// The most tasks of one branch that [`branch_reach`] looks at.
const MAX_BRANCH: usize = 10_000;

/// Each (grant, task) pair in which a live `task-write` grant reaches TASK or a task below it (`parent_of`): what
/// a change of a parent link must not add to. `None` when a grant is live and the branch is too large to check.
pub(crate) fn branch_reach(
    conn: &Connection,
    task: i64,
    now: f64,
) -> Result<Option<std::collections::BTreeSet<(i64, i64)>>, urdr::SqliteError> {
    let mut reach = std::collections::BTreeSet::new();
    let grants: Vec<Grant> = live(conn)?
        .into_iter()
        .filter(|g| g.access == Access::TaskWrite && g.ops.is_some() && g.active(now))
        .collect();
    if grants.is_empty() {
        return Ok(Some(reach));
    }
    let mut branch = std::collections::BTreeSet::from([task]);
    let mut todo = vec![task];
    let mut below =
        conn.prepare("select dst from link where src = ?1 and kind = 'parent_of' and tx_to = ?2")?;
    while let Some(at) = todo.pop() {
        for dst in below.query_map((at, urdr::graph::schema::SENTINEL), |r| r.get::<_, i64>(0))? {
            let dst = dst?;
            if branch.insert(dst) {
                if branch.len() > MAX_BRANCH {
                    return Ok(None);
                }
                todo.push(dst);
            }
        }
    }
    for t in branch {
        let Some(e) = entity::by_n(conn, t)? else {
            continue;
        };
        for g in &grants {
            if covers(conn, &g.what, t, e.project)? {
                reach.insert((g.n, t));
            }
        }
    }
    Ok(Some(reach))
}

/// Whether CALLER holds an active `task-write` grant that names every one of OPS for TASK (an entity `n`). The user
/// always may. A grant opens writes across projects when it names that project, plan or task. `status.done` grants
/// are inert while "only I close my tasks" is on ([`crate::tracker::CloseRule`]).
pub fn may_write_task(
    conn: &Connection,
    caller: &Caller,
    closes: &crate::tracker::CloseRule,
    task: i64,
    ops: &[&str],
    now: f64,
) -> Result<bool, urdr::SqliteError> {
    if caller.class == Class::User {
        return Ok(true);
    }
    let Some(t) = entity::by_n(conn, task)? else {
        return Ok(false);
    };
    if t.kind != "task" || t.retired_tx.is_some() {
        return Ok(false);
    }
    let inert = ops.contains(&"status.done") && closes.only_user_closes();
    if inert {
        return Ok(false);
    }
    let mut held = vec![false; ops.len()];
    for g in live(conn)? {
        if g.access != Access::TaskWrite || !g.active(now) || !g.who.matches(caller) {
            continue;
        }
        let Some(list) = &g.ops else { continue };
        if !ops
            .iter()
            .zip(held.iter())
            .any(|(o, h)| !h && list.iter().any(|l| l == o))
        {
            continue;
        }
        if covers(conn, &g.what, task, t.project)? {
            for (o, h) in ops.iter().zip(held.iter_mut()) {
                *h |= list.iter().any(|l| l == o);
            }
        }
    }
    Ok(held.iter().all(|h| *h))
}

/// Edit grant ID: its operations (a `task-write` grant's) and its expiry (`Some(None)` clears it). False when there
/// is no active grant ID. The guard refuses any class but `User`.
pub fn edit(
    tx: &mut Tx<'_>,
    id: &str,
    ops: Option<Vec<String>>,
    expires: Option<Option<f64>>,
) -> Result<bool, WriteError> {
    user_only(tx)?;
    let Some(e) = entity::by_id(tx.sql(), id)? else {
        return Ok(false);
    };
    if e.kind != "grant" || e.retired_tx.is_some() || e.status.as_deref() != Some("active") {
        return Ok(false);
    }
    let access = e.data.get("access").and_then(Value::as_str);
    let mut patch = serde_json::Map::new();
    if let Some(list) = ops {
        if access != Some("task-write") || !ops_ok(&list) {
            return Err(refused(
                "only a task-write grant has operations: create, update.title|body|acceptance|priority|labels, status.<status> (never parked), note, link, split, claim",
            ));
        }
        patch.insert("ops".into(), json!(list));
    }
    match expires {
        Some(Some(t)) if !t.is_finite() || t <= tx.at() => {
            return Err(refused("a grant expires in the future"));
        }
        Some(Some(t)) => {
            patch.insert("expires".into(), json!(t));
        }
        Some(None) => {
            patch.insert("expires".into(), Value::Null);
        }
        None => {}
    }
    if patch.is_empty() {
        return Err(refused("nothing to change: name operations or an expiry"));
    }
    entity::update(
        tx,
        e.n,
        None,
        Changes {
            data_patch: Some(Value::Object(patch)),
            ..Changes::default()
        },
    )?;
    Ok(true)
}

/// A new `task-write` grant (the guard refuses it from any class but `User`): WHO may do OPS ([`op_ok`]) on the
/// tasks WHAT names (a project, a plan, a task and its descendants), until EXPIRES. `status.parked` is never granted.
pub fn create_task_write(
    tx: &mut Tx<'_>,
    who: Who,
    what: What,
    ops: Vec<String>,
    expires: Option<f64>,
) -> Result<Grant, WriteError> {
    create_with(
        tx,
        who,
        what,
        Access::TaskWrite,
        Extras {
            ops: Some(ops),
            ..Extras::default()
        },
        expires,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::options;
    use crate::scope::testkit::{db, project, task, user, write};
    use urdr::graph::entity::Home;
    use urdr::graph::entity::{EntityNew, Origin};
    use urdr::graph::guard::Target;
    use urdr::graph::walk::{Scope as _, Seen};
    use urdr::graph::{TxMeta, TxState};

    const NOW: f64 = 2_000_000_000.0;

    fn agent(project: Option<i64>, sid: &str, profile: Option<&str>) -> Caller {
        Caller {
            class: Class::Agent,
            actor: format!("agent:{sid}"),
            session: Some(sid.into()),
            profile: profile.map(Into::into),
            job: None,
            project,
        }
    }

    #[test]
    fn an_agent_lists_only_its_own_grants() {
        let (_d, _p, mut conn) = db();
        let (a, b, c) = (
            project(&mut conn, "a"),
            project(&mut conn, "b"),
            project(&mut conn, "c"),
        );
        let made: Vec<Grant> = [
            (Who::Project(a), What::Project(b)),
            (Who::Profile("review".into()), What::All),
            (Who::Session("s9".into()), What::Project(b)),
            (Who::Project(c), What::Project(a)),
        ]
        .into_iter()
        .map(|(who, what)| {
            write(&mut conn, user(), |tx| {
                create(tx, who, what, Access::Read, None)
            })
            .unwrap()
        })
        .collect();
        let me = agent(Some(a), "s1", Some("review"));
        let seen: Vec<String> = list(&conn, &me, &Filter::default(), NOW)
            .unwrap()
            .into_iter()
            .map(|g| g.id)
            .collect();
        assert_eq!(seen, [made[0].id.clone(), made[1].id.clone()]);
        // The user sees them all; a filter narrows.
        assert_eq!(
            list(&conn, &Caller::user(), &Filter::default(), NOW)
                .unwrap()
                .len(),
            4
        );
        let only = Filter {
            who: Some(Who::Project(c)),
            active: Some(true),
        };
        assert_eq!(
            list(&conn, &Caller::user(), &only, NOW).unwrap()[0].id,
            made[3].id
        );
        // An agent asking for another's grants by filter gets nothing.
        assert!(list(&conn, &me, &only, NOW).unwrap().is_empty());
        // Revoked ones are listed as inactive.
        write(&mut conn, user(), |tx| revoke(tx, &made[0].id)).unwrap();
        let inactive = Filter {
            who: None,
            active: Some(false),
        };
        let gone = list(&conn, &me, &inactive, NOW).unwrap();
        assert_eq!(gone.len(), 1);
        assert_eq!(gone[0].status, "revoked");
    }

    /// A grant write a test expects to be refused.
    type Write = Box<dyn Fn(&mut Tx<'_>) -> Result<Grant, WriteError>>;

    /// A plan entity ID, written by the user.
    fn plan(conn: &mut Connection, id: &str) {
        write(conn, user(), |tx| {
            entity::create(
                tx,
                EntityNew {
                    id: id.into(),
                    kind: "plan".into(),
                    home: Home::found(None, "a fixture"),
                    title: Some("p".into()),
                    status: None,
                    body: None,
                    priority: None,
                    assignee: None,
                    data: json!({}),
                    origin: Origin::Recorded,
                    source: None,
                },
            )
        })
        .unwrap();
    }

    #[test]
    fn matrix_grant_only_from_user_class() {
        let (_d, _p, mut conn) = db();
        plan(&mut conn, "plan:p1");
        for class in [Class::Agent, Class::Ext, Class::System] {
            let r = write(&mut conn, TxMeta::new("agent:s1", class, "test"), |tx| {
                create_matrix(tx, sid("s1"), "browser", None, None, None, 1)
            });
            assert_eq!(
                r,
                Err(WriteError::Refused(GRANTS_ARE_THE_USERS.into())),
                "{class:?}"
            );
        }
        // the user's: a session's, a plan's, with a host for browser.web and a target for browser.private
        let target = json!({"host": "printer.lan", "port": 631});
        let made: Vec<Grant> = [
            (sid("s1"), "browser", None, None),
            (Who::Plan("plan:p1".into()), "browser.web", None, None),
            (sid("s1"), "browser.web", None, Some("example.com:443")),
            (sid("s1"), "browser.private", Some(target.clone()), None),
        ]
        .into_iter()
        .map(|(who, a, t, h)| {
            write(&mut conn, user(), |tx| {
                create_matrix(tx, who, a, t, h.map(Into::into), None, 7)
            })
            .unwrap()
        })
        .collect();
        assert_eq!(made[0].access, Access::Matrix);
        assert_eq!(made[0].card, Some(7));
        // they read back as written, and open no store access
        assert_eq!(live(&conn).unwrap(), made);
        let data: String = conn
            .query_row(
                "select data from entity where id = ?1",
                [&made[3].id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&data).unwrap(),
            json!({"who": {"session": "s1"}, "what": {"matrix": "browser.private", "target": target},
                   "access": "matrix", "card": 7})
        );
        let other = project(&mut conn, "other");
        let me = agent(None, "s1", None);
        let s = crate::scope::for_caller(&conn, &me, NOW).unwrap();
        assert_eq!(s.allows(Some(other)), Seen::Hidden);
        // malformed ones are refused: another row, a host on browser, a private grant without its target, a plan
        // that is not one, a plan for another access, a project for a matrix grant, a bad host
        let bad: Vec<Write> = vec![
            Box::new(|tx| create_matrix(tx, sid("s1"), "push.main", None, None, None, 1)),
            Box::new(|tx| {
                create_matrix(tx, sid("s1"), "browser", None, Some("a:1".into()), None, 1)
            }),
            Box::new(|tx| create_matrix(tx, sid("s1"), "browser.private", None, None, None, 1)),
            Box::new(|tx| create_matrix(tx, sid("s1"), "browser", Some(json!("x")), None, None, 1)),
            Box::new(|tx| {
                create_matrix(
                    tx,
                    Who::Plan("plan:nope".into()),
                    "browser",
                    None,
                    None,
                    None,
                    1,
                )
            }),
            Box::new(|tx| {
                create(
                    tx,
                    Who::Plan("plan:p1".into()),
                    What::All,
                    Access::Read,
                    None,
                )
            }),
            Box::new(|tx| {
                create_matrix(tx, Who::Profile("p".into()), "browser", None, None, None, 1)
            }),
            Box::new(|tx| {
                create_matrix(
                    tx,
                    sid("s1"),
                    "browser.web",
                    None,
                    Some("no-port".into()),
                    None,
                    1,
                )
            }),
        ];
        for (i, f) in bad.iter().enumerate() {
            assert!(
                matches!(write(&mut conn, user(), f), Err(WriteError::Refused(_))),
                "case {i}"
            );
        }
        // a row with a matrix what under another access, or a plan under read, opens nothing when read back
        for (i, data) in [
            json!({"who": {"session": "s1"}, "what": {"matrix": "browser"}, "access": "read"}),
            json!({"who": {"plan": "plan:p1"}, "what": "*", "access": "read"}),
            json!({"who": {"session": "s1"}, "what": {"matrix": "browser", "x": 1}, "access": "matrix"}),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(parse(1, format!("grant:{i}"), Some("active".into()), &data.to_string()), None);
        }
    }

    #[test]
    fn once_expires() {
        let (_d, _p, mut conn) = db();
        plan(&mut conn, "plan:p1");
        let (once, at) = write(&mut conn, user(), |tx| {
            let at = tx.at();
            let g = create_matrix(
                tx,
                sid("s1"),
                "browser.web",
                None,
                Some("example.com:443".into()),
                Some(at + 600.0),
                3,
            )?;
            create_matrix(
                tx,
                Who::Plan("plan:p1".into()),
                "browser",
                None,
                None,
                None,
                4,
            )?;
            create_matrix(tx, sid("s2"), "browser.web", None, None, None, 5)?;
            Ok((g, at))
        })
        .unwrap();
        let ids = |conn: &Connection,
                   a: &str,
                   s: Option<&str>,
                   p: Option<&str>,
                   now: f64|
         -> Vec<Option<i64>> {
            matrix_grants_for(conn, a, s, p, now)
                .unwrap()
                .into_iter()
                .map(|g| g.card)
                .collect()
        };
        // a once grant covers its session inside the window, and nothing after it
        assert_eq!(
            ids(&conn, "browser.web", Some("s1"), None, at + 599.0),
            [Some(3)]
        );
        assert!(ids(&conn, "browser.web", Some("s1"), None, at + 600.0).is_empty());
        assert_eq!(once.expires, Some(at + 600.0));
        // a grant is for its action, its session or its plan only
        assert!(ids(&conn, "browser", Some("s1"), None, at).is_empty());
        assert_eq!(
            ids(&conn, "browser", Some("s1"), Some("plan:p1"), at),
            [Some(4)]
        );
        assert!(ids(&conn, "browser", None, Some("plan:p2"), at).is_empty());
        assert_eq!(
            ids(&conn, "browser.web", Some("s2"), None, at + 1e6),
            [Some(5)]
        );
        // a revoked one is gone
        write(&mut conn, user(), |tx| revoke(tx, &once.id)).unwrap();
        assert!(ids(&conn, "browser.web", Some("s1"), None, at).is_empty());
        // an expiry in the past is refused
        let r = write(&mut conn, user(), |tx| {
            let at = tx.at();
            create_matrix(tx, sid("s1"), "browser", None, None, Some(at - 1.0), 1)
        });
        assert!(matches!(r, Err(WriteError::Refused(_))));
    }

    /// A run is recorded by the hub itself: an agent tx, an `ext` tx and a user tx are each refused (the user's
    /// edit of a run would be a forged record too); `Class::System` writes one.
    #[test]
    fn a_run_written_by_an_agent_or_the_user_is_refused() {
        let (_d, _p, mut conn) = db();
        let run = |id: &str| EntityNew {
            id: id.into(),
            kind: "run".into(),
            home: Home::found(None, "a fixture"),
            title: Some("a run".into()),
            status: Some("done".into()),
            body: None,
            priority: None,
            assignee: None,
            data: json!({}),
            origin: Origin::Recorded,
            source: None,
        };
        for (i, meta) in [
            TxMeta::new("agent:s1", Class::Agent, "mcp:task_write/create"),
            TxMeta::new("ext:claude:1-ab", Class::Ext, "mcp:note_add"),
            user(),
        ]
        .into_iter()
        .enumerate()
        {
            let class = meta.class;
            let r = write(&mut conn, meta, |tx| {
                entity::create(tx, run(&format!("run:forged{i}")))
            });
            assert_eq!(
                r.map(drop),
                Err(WriteError::Refused(RUNS_ARE_THE_HUBS.into())),
                "{class:?}"
            );
        }
        let made = write(
            &mut conn,
            TxMeta::new("hub", Class::System, "proto:coord/x"),
            |tx| entity::create(tx, run("run:made")),
        )
        .unwrap();
        assert_eq!(made.id, "run:made");
        // `graph/import` (the user's own restore of an export) writes as the system, so a backup keeps its runs
        let restored = write(
            &mut conn,
            TxMeta::new("import", Class::System, "import"),
            |tx| entity::create(tx, run("run:restored")),
        )
        .unwrap();
        assert_eq!(restored.id, "run:restored");
    }

    /// Every way a write of kind `grant` (or a `setting:` key) reaches the store, from every class: only `User`
    /// passes. Task 14 adds `task_write` and `note_add` with `kind: "grant"`; Task 15a the `put-parsed` row form.
    #[test]
    fn every_agent_reachable_write_is_refused() {
        saman::entry(|b2| {
        let (_d, _p, mut conn) = db();
        let (a, b) = (project(&mut conn, "a"), project(&mut conn, "b"));
        let existing = write(&mut conn, user(), |tx| {
            create(tx, Who::Project(a), What::Project(b), Access::Read, None)
        })
        .unwrap();

        let proposed = |class| {
            let mut m = TxMeta::new("agent:s1", class, "mcp:task_write/create");
            m.state = TxState::Proposed;
            m
        };
        let metas: Vec<(&str, TxMeta, Origin)> = vec![
            (
                "agent",
                TxMeta::new("agent:s1", Class::Agent, "mcp:task_write/create"),
                Origin::Recorded,
            ),
            (
                "ext",
                TxMeta::new("ext:claude:1-ab", Class::Ext, "mcp:note_add"),
                Origin::Recorded,
            ),
            (
                "hub",
                TxMeta::new("hub", Class::System, "proto:coord/x"),
                Origin::Recorded,
            ),
            ("proposed agent", proposed(Class::Agent), Origin::Recorded),
            ("proposed ext", proposed(Class::Ext), Origin::Recorded),
            (
                "import",
                TxMeta::new("import", Class::System, "import"),
                Origin::Imported,
            ),
            (
                "put-parsed",
                TxMeta::new("scan:/w/a", Class::System, "scan"),
                Origin::Parsed,
            ),
            ("user", user(), Origin::Recorded),
            ("proposed user", proposed(Class::User), Origin::Recorded),
        ];
        let raw = move |origin: Origin, i: usize| EntityNew {
            id: format!("grant:forged{i}"),
            kind: "grant".into(),
            home: Home::found(None, "a fixture"),
            title: Some("forged".into()),
            status: Some("active".into()),
            body: None,
            priority: None,
            assignee: None,
            data: json!({"who": {"project": a}, "what": "*", "access": "read"}),
            origin,
            source: None,
        };
        type Op = Box<dyn Fn(&mut Tx<'_>, Origin, usize) -> Result<(), WriteError>>;
        let (gn, gid) = (existing.n, existing.id.clone());
        let ops: Vec<(&str, Op)> = vec![
            (
                "entity::create",
                Box::new(move |tx: &mut Tx<'_>, o: Origin, i: usize| {
                    entity::create(tx, raw(o, i)).map(drop)
                }),
            ),
            (
                "grants::create",
                Box::new(move |tx: &mut Tx<'_>, _: Origin, _: usize| {
                    create(tx, Who::Project(a), What::All, Access::Read, None).map(drop)
                }),
            ),
            (
                "grants::create_options",
                Box::new(move |tx: &mut Tx<'_>, _: Origin, _: usize| {
                    create_options(tx, Who::Project(a), What::OptionsGlobal, None, None).map(drop)
                }),
            ),
            (
                "entity::update",
                Box::new(move |tx: &mut Tx<'_>, _: Origin, _: usize| {
                    entity::update(
                        tx,
                        gn,
                        None,
                        Changes {
                            data_patch: Some(json!({"what": "*"})),
                            ..Changes::default()
                        },
                    )
                    .map(drop)
                }),
            ),
            (
                "grants::revoke",
                Box::new(move |tx: &mut Tx<'_>, _: Origin, _: usize| revoke(tx, &gid).map(drop)),
            ),
            (
                "entity::retire",
                Box::new(move |tx: &mut Tx<'_>, _: Origin, _: usize| entity::retire(tx, gn)),
            ),
        ];
        let mut i = 0;
        for (who, meta, origin) in &metas {
            for (what, op) in &ops {
                i += 1;
                let got = {
                    let mut tx =
                        Tx::for_test(&mut conn, meta.clone(), crate::scope::testkit::guard());
                    op(&mut tx, *origin, i)
                    // Dropped: rolled back, so every case starts from the same rows.
                };
                // the hub's own timer moves a stored grant's lifecycle (expires, retires it): the store lets the
                // `hub` actor write a grant that exists, never make one
                let hub_move =
                    *who == "hub" && matches!(*what, "entity::update" | "entity::retire");
                if meta.class == Class::User || hub_move {
                    assert_eq!(got, Ok(()), "{who}: {what}");
                } else {
                    assert_eq!(
                        got,
                        Err(WriteError::Refused(GRANTS_ARE_THE_USERS.into())),
                        "{who}: {what}"
                    );
                }
            }
        }
        // Nothing forged reached the rows.
        assert_eq!(
            list(&conn, &Caller::user(), &Filter::default(), NOW).unwrap(),
            [existing]
        );

        // Kind `option` (Urdr Task 10b): the user writes any well-formed id; an agent only under a matching
        // `options` grant, never a deny-listed name; an outside agent only under its card's own grant; every other
        // class never.
        let (pa, pb) = (bare(&conn, a), bare(&conn, b));
        let ids = [
            "option:global:fill-column".to_string(),
            format!("option:private/{pa}:fill-column"),
        ];
        let mine = write(&mut conn, user(), |tx| {
            entity::create(
                tx,
                option(&format!("option:shared/{pa}:tab-width"), Some(a)),
            )
        })
        .unwrap()
        .n;
        // s1: a global grant for another name; s2: a global `*` grant; s3: a project grant (its project is a);
        // s4: a project grant to project b; s5: nothing; s6: a revoked global grant; s7: a read grant to `*`;
        // the outside agent: a global grant by session.
        let grant = |conn: &mut Connection, who: Who, what: What, names: Option<&[&str]>| {
            write(conn, user(), |tx| {
                create_options(
                    tx,
                    who,
                    what,
                    names.map(|n| n.iter().map(|s| s.to_string()).collect()),
                    None,
                )
            })
            .unwrap()
        };
        grant(
            &mut conn,
            sid("s1"),
            What::OptionsGlobal,
            Some(&["tab-width"]),
        );
        grant(&mut conn, sid("s2"), What::OptionsGlobal, Some(&["*"]));
        grant(&mut conn, sid("s3"), What::OptionsProject, None);
        grant(&mut conn, Who::Project(b), What::OptionsProject, None);
        let gone = grant(&mut conn, sid("s6"), What::OptionsGlobal, None);
        write(&mut conn, user(), |tx| revoke(tx, &gone.id)).unwrap();
        write(&mut conn, user(), |tx| {
            create(tx, sid("s7"), What::All, Access::Read, None)
        })
        .unwrap();
        grant(&mut conn, sid("ext:claude:1-ab"), What::OptionsGlobal, None);

        let agent_in = |s: &str, p: Option<i64>, proposed: bool| {
            let mut m = agent(p, s, None).tx_meta("mcp:settings_change");
            if proposed {
                m.state = TxState::Proposed;
            }
            m
        };
        let mut ext = TxMeta::new("ext:claude:1-ab", Class::Ext, "mcp:settings_change");
        ext.session = Some("ext:claude:1-ab".into());
        ext.project = Some(a);
        let new_at = |id: String, p: Option<i64>| -> Op {
            Box::new(move |tx: &mut Tx<'_>, _: Origin, _: usize| {
                entity::create(tx, option(&id, p)).map(drop)
            })
        };
        let origin_at = |id: String, p: Option<i64>, origin: Origin| -> Op {
            Box::new(move |tx: &mut Tx<'_>, _: Origin, _: usize| {
                let mut e = option(&id, p);
                e.origin = origin;
                entity::create(tx, e).map(drop)
            })
        };
        let parsed_at = |id: String, p: Option<i64>| origin_at(id, p, Origin::Parsed);
        let scan = || TxMeta::new("scan:/w/a", Class::System, options::SCAN_TOOL);
        let agent_tool = |s: &str, p: Option<i64>, tool: &str| agent(p, s, None).tx_meta(tool);
        let mut ext_scan = TxMeta::new("ext:claude:1-ab", Class::Ext, options::SCAN_TOOL);
        ext_scan.project = Some(a);
        // A global setting you recorded, a task (an `n` that is no project) and a retired project.
        let global = write(&mut conn, user(), |tx| {
            entity::create(tx, option("option:global:indent-tabs-mode", None))
        })
        .unwrap()
        .n;
        let not_a_project = crate::scope::testkit::task(&mut conn, user(), a, "t");
        let r = project(&mut conn, "r");
        let pr = bare(&conn, r);
        write(&mut conn, user(), |tx| entity::retire(tx, r)).unwrap();
        let rows: Vec<(&str, TxMeta, Op, Result<(), &str>)> = vec![
            (
                "no grant: global",
                agent_in("s5", Some(a), false),
                new_at(ids[0].clone(), None),
                Err(options::NO_GRANT),
            ),
            (
                "no grant: private",
                agent_in("s5", Some(a), false),
                new_at(ids[1].clone(), Some(a)),
                Err(options::NO_GRANT),
            ),
            (
                "no grant: update",
                agent_in("s5", Some(a), false),
                Box::new(move |tx: &mut Tx<'_>, _: Origin, _: usize| {
                    let patch = Changes {
                        data_patch: Some(json!({"value": "8"})),
                        ..Changes::default()
                    };
                    entity::update(tx, mine, None, patch).map(drop)
                }),
                Err(options::NO_GRANT),
            ),
            (
                "no grant: retire",
                agent_in("s5", Some(a), false),
                Box::new(move |tx: &mut Tx<'_>, _: Origin, _: usize| entity::retire(tx, mine)),
                Err(options::NO_GRANT),
            ),
            (
                "a grant for another name",
                agent_in("s1", Some(a), false),
                new_at(ids[0].clone(), None),
                Err(options::NO_GRANT),
            ),
            (
                "a global grant is not a project grant",
                agent_in("s1", Some(a), false),
                new_at(format!("option:private/{pa}:tab-width"), Some(a)),
                Err(options::NO_GRANT),
            ),
            (
                "a grant to another project",
                agent_in("s4", Some(a), false),
                new_at(ids[1].clone(), Some(a)),
                Err(options::NO_GRANT),
            ),
            (
                "another project's settings",
                agent_in("s3", Some(a), false),
                new_at(format!("option:shared/{pb}:fill-column"), Some(b)),
                Err(options::NOT_ITS_PROJECT),
            ),
            (
                "its id under another project",
                agent_in("s3", Some(a), false),
                new_at(ids[1].clone(), Some(b)),
                Err(options::NOT_ITS_PROJECT),
            ),
            (
                "another project's id under its own project",
                agent_in("s3", Some(a), false),
                new_at(format!("option:shared/{pb}:fill-column"), Some(a)),
                Err(options::NOT_ITS_PROJECT),
            ),
            (
                "a project grant, no project",
                agent_in("s3", None, false),
                new_at(ids[1].clone(), Some(a)),
                Err(options::NOT_ITS_PROJECT),
            ),
            (
                "a root- folder",
                agent_in("s3", Some(a), false),
                new_at("option:private/root-0123456789ab:fill-column".into(), None),
                Err(options::NOT_ITS_PROJECT),
            ),
            (
                "a project grant is not a global grant",
                agent_in("s3", Some(a), false),
                new_at(ids[0].clone(), None),
                Err(options::NO_GRANT),
            ),
            (
                "a global id with a project",
                agent_in("s2", Some(a), false),
                new_at(ids[0].clone(), Some(a)),
                Err(options::NOT_ITS_PROJECT),
            ),
            (
                "deny-listed under *",
                agent_in("s2", Some(a), false),
                new_at("option:global:agents.allow-unsandboxed".into(), None),
                Err(options::DENIED),
            ),
            (
                "deny-listed by prefix under *",
                agent_in("s2", Some(a), false),
                new_at("option:global::a-keyword".into(), None),
                Err(options::DENIED),
            ),
            (
                "deny-listed by suffix under *",
                agent_in("s2", Some(a), false),
                new_at(
                    "option:global:mode/python-mode:python-shell-interpreter".into(),
                    None,
                ),
                Err(options::DENIED),
            ),
            (
                "deny-listed in its own project",
                agent_in("s3", Some(a), false),
                new_at(
                    format!("option:shared/{pa}:dir/src/:after-save-hook"),
                    Some(a),
                ),
                Err(options::DENIED),
            ),
            (
                "a revoked grant",
                agent_in("s6", Some(a), false),
                new_at(ids[0].clone(), None),
                Err(options::NO_GRANT),
            ),
            (
                "a read grant",
                agent_in("s7", Some(a), false),
                new_at(ids[0].clone(), None),
                Err(options::NO_GRANT),
            ),
            (
                "a proposed tx, no grant",
                agent_in("s5", Some(a), true),
                new_at(ids[0].clone(), None),
                Err(options::NO_GRANT),
            ),
            (
                "a proposed tx, deny-listed",
                agent_in("s2", Some(a), true),
                new_at("option:global:agents.hook-rules".into(), None),
                Err(options::DENIED),
            ),
            // an outside agent is checked as an agent, but only its card's own grant covers it (work tracking §5.11)
            (
                "an outside agent with a grant",
                ext,
                new_at(ids[0].clone(), None),
                Err(options::NO_GRANT),
            ),
            (
                "the hub",
                TxMeta::new("hub", Class::System, "proto:coord/x"),
                new_at(ids[0].clone(), None),
                Err(options::SETTINGS_ARE_THE_USERS),
            ),
            (
                "an import",
                TxMeta::new("import", Class::System, "import"),
                new_at(ids[0].clone(), None),
                Err(options::SETTINGS_ARE_THE_USERS),
            ),
            (
                "the hub, a repository's shared id made parsed",
                TxMeta::new("hub", Class::System, "proto:coord/x"),
                parsed_at(format!("option:shared/{pa}:fill-column"), Some(a)),
                Err(options::SETTINGS_ARE_THE_USERS),
            ),
            (
                "an import, a repository's shared id made parsed",
                TxMeta::new("import", Class::System, "import"),
                parsed_at(format!("option:shared/{pa}:fill-column"), Some(a)),
                Err(options::SETTINGS_ARE_THE_USERS),
            ),
            // The scan (Task 24, the manager's ruling): a repository's shared settings only, made parsed, in the
            // repository's own project; never your global or private settings.
            (
                "put-parsed: a global id",
                scan(),
                parsed_at("option:global:fill-column".into(), None),
                Err(options::SETTINGS_ARE_THE_USERS),
            ),
            (
                "put-parsed: a global mode id",
                scan(),
                parsed_at("option:global:mode/c-mode:fill-column".into(), None),
                Err(options::SETTINGS_ARE_THE_USERS),
            ),
            (
                "put-parsed: a private id",
                scan(),
                parsed_at(format!("option:private/{pa}:fill-column"), Some(a)),
                Err(options::SETTINGS_ARE_THE_USERS),
            ),
            (
                "put-parsed: a private root- id",
                scan(),
                parsed_at("option:private/root-0123456789ab:fill-column".into(), None),
                Err(options::SETTINGS_ARE_THE_USERS),
            ),
            (
                "put-parsed: a shared id made recorded",
                scan(),
                new_at(format!("option:shared/{pa}:fill-column"), Some(a)),
                Err(options::SETTINGS_ARE_THE_USERS),
            ),
            (
                "put-parsed: a shared id made imported",
                scan(),
                origin_at(
                    format!("option:shared/{pa}:fill-column"),
                    Some(a),
                    Origin::Imported,
                ),
                Err(options::SETTINGS_ARE_THE_USERS),
            ),
            (
                "put-parsed: another project's shared id",
                scan(),
                parsed_at(format!("option:shared/{pb}:fill-column"), Some(a)),
                Err(options::NOT_THE_REPOSITORYS),
            ),
            (
                "put-parsed: its shared id under another project",
                scan(),
                parsed_at(format!("option:shared/{pa}:fill-column"), Some(b)),
                Err(options::NOT_THE_REPOSITORYS),
            ),
            (
                "put-parsed: its shared id under no project",
                scan(),
                parsed_at(format!("option:shared/{pa}:fill-column"), None),
                Err(options::NOT_THE_REPOSITORYS),
            ),
            (
                "put-parsed: a root- shared id under a project",
                scan(),
                parsed_at(
                    "option:shared/root-0123456789ab:fill-column".into(),
                    Some(a),
                ),
                Err(options::NOT_THE_REPOSITORYS),
            ),
            (
                "put-parsed: a shared id under a task, not a project",
                scan(),
                parsed_at(
                    format!("option:shared/{pa}:fill-column"),
                    Some(not_a_project),
                ),
                Err(options::NOT_THE_REPOSITORYS),
            ),
            (
                "put-parsed: a shared id of a retired project",
                scan(),
                parsed_at(format!("option:shared/{pr}:fill-column"), Some(r)),
                Err(options::NOT_THE_REPOSITORYS),
            ),
            (
                "put-parsed: a new version of a global setting",
                scan(),
                Box::new(move |tx: &mut Tx<'_>, _: Origin, _: usize| {
                    let patch = Changes {
                        data_patch: Some(json!({"value": "8"})),
                        ..Changes::default()
                    };
                    entity::update(tx, global, None, patch).map(drop)
                }),
                Err(options::SETTINGS_ARE_THE_USERS),
            ),
            (
                "put-parsed: a global setting retired",
                scan(),
                Box::new(move |tx: &mut Tx<'_>, _: Origin, _: usize| entity::retire(tx, global)),
                Err(options::SETTINGS_ARE_THE_USERS),
            ),
            (
                "put-parsed: a malformed id",
                scan(),
                parsed_at("option:shared/:x".into(), Some(a)),
                Err(""),
            ),
            (
                "an agent's tx with the scan's tool",
                agent_tool("s5", Some(a), options::SCAN_TOOL),
                parsed_at(format!("option:shared/{pa}:fill-column"), Some(a)),
                Err(options::NO_GRANT),
            ),
            (
                "an outside agent's tx with the scan's tool",
                ext_scan,
                parsed_at(format!("option:shared/{pa}:fill-column"), Some(a)),
                Err(options::NO_GRANT),
            ),
            (
                "control: put-parsed, its shared id",
                scan(),
                parsed_at(
                    format!("option:shared/{pa}:dir/src/:mode/c-mode:c-basic-offset"),
                    Some(a),
                ),
                Ok(()),
            ),
            (
                "control: put-parsed, a root- folder's shared id",
                scan(),
                parsed_at("option:shared/root-0123456789ab:tab-width".into(), None),
                Ok(()),
            ),
            (
                "control: put-parsed, a new version of a shared setting you recorded",
                scan(),
                Box::new(move |tx: &mut Tx<'_>, _: Origin, _: usize| {
                    let patch = Changes {
                        data_patch: Some(json!({"value": "8"})),
                        ..Changes::default()
                    };
                    entity::update(tx, mine, None, patch).map(drop)
                }),
                Ok(()),
            ),
            (
                "a malformed id, even the user's",
                user(),
                new_at("option:global:".into(), None),
                Err(""),
            ),
            // The controls: what the grants do allow, so the rows above are not refused for another reason.
            (
                "control: its name",
                agent_in("s1", Some(a), false),
                new_at("option:global:tab-width".into(), None),
                Ok(()),
            ),
            (
                "control: a proposed tx under *",
                agent_in("s2", Some(a), true),
                new_at(ids[0].clone(), None),
                Ok(()),
            ),
            (
                "control: its own project",
                agent_in("s3", Some(a), false),
                new_at(ids[1].clone(), Some(a)),
                Ok(()),
            ),
            (
                "control: the user, deny-listed",
                user(),
                new_at("option:global:agents.hook-rules".into(), None),
                Ok(()),
            ),
            (
                "control: the user, anywhere",
                user(),
                new_at(format!("option:shared/{pb}:x"), Some(b)),
                Ok(()),
            ),
        ];
        for (i, (what, meta, op, want)) in rows.iter().enumerate() {
            let got = {
                let mut tx = Tx::for_test(&mut conn, meta.clone(), crate::scope::testkit::guard());
                op(&mut tx, Origin::Recorded, i)
            };
            match want {
                Ok(()) => assert_eq!(got, Ok(()), "{what}"),
                Err("") => assert!(
                    matches!(&got, Err(WriteError::Refused(t)) if t.starts_with("not an option id")),
                    "{what}: {got:?}"
                ),
                Err(text) => assert_eq!(got, Err(WriteError::Refused((*text).into())), "{what}"),
            }
        }
        // put-parsed itself: a repository's `.drgnx/settings.toml` brings its shared settings in as parsed entities of
        // the repository's project; a global or private id there, or an option of any other file, refuses its source.
        conn.execute_batch(
            "create table if not exists parsed_file (path text primary key, mtime real);
             create table if not exists meta (key text primary key, value text);",
        )
        .unwrap();
        let home = _d.path().join("home");
        eitri::fs::create_dir_all(b2, &home).unwrap();
        let deny = crate::deny::DenyList::load(b2, &home, &_d.path().join("config"));
        let file = "/w/a/.drgnx/settings.toml";
        let opt = |id: String| json!({"id": id, "kind": "option", "data": {"value": "80", "file": file, "line": 1}});
        let shared = format!("option:shared/{pa}:fill-column");
        let req: crate::parsed::PutParsed = serde_json::from_value(json!({"sources": [
            {"source": {"kind": "file", "path": file}, "mtime": 1.0, "entities": [opt(shared.clone())]},
            {"source": {"kind": "file", "path": "/w/a/.drgnx/global.el"},
             "entities": [opt("option:global:fill-column".into())]},
            {"source": {"kind": "file", "path": "/w/b/.drgnx/settings.toml"},
             "entities": [opt("option:global:tab-width".into())]},
            {"source": {"kind": "file", "path": "/w/c/.drgnx/settings.toml"},
             "entities": [opt(format!("option:private/{pa}:tab-width"))]},
        ]}))
        .unwrap();
        let mut projects = crate::project::ProjectCache::default();
        projects.insert(
            "/w/a/.drgnx".into(),
            Some(crate::scope::testkit::project_ref("a")),
        );
        let answer = write(&mut conn, scan(), |tx| {
            crate::parsed::put_with(b2, tx, &deny, &mut projects, req)
        })
        .unwrap();
        assert_eq!((answer.changed, answer.refused.len()), (1, 3));
        let e = entity::by_id(&conn, &shared).unwrap().unwrap();
        assert_eq!(
            (e.origin, e.project, e.source.as_deref()),
            (Origin::Parsed, Some(a), Some(file))
        );
        let by: (String, String, String) = conn
            .query_row(
                "select actor, class, tool from tx where id = ?1",
                [e.created_tx],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(by, ("scan:/w/a".into(), "system".into(), "scan".into()));
        let stored: Vec<String> = conn
            .prepare("select id from entity where kind = 'option' order by id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            stored,
            [
                "option:global:indent-tabs-mode".to_string(),
                shared,
                format!("option:shared/{pa}:tab-width"),
            ],
            "the user's two and the repository's one"
        );
    }).unwrap();
    }

    /// The guard's target for a write to the stored option ID in PROJECT.
    fn at(id: &str, project: Option<i64>) -> Target<'_> {
        Target {
            id,
            project,
            origin: None,
            content: true,
        }
    }

    fn sid(s: &str) -> Who {
        Who::Session(s.into())
    }

    /// Project N's id without `project:`, as option ids carry it.
    fn bare(conn: &Connection, n: i64) -> String {
        let id = entity::by_n(conn, n).unwrap().unwrap().id;
        id.strip_prefix("project:").unwrap().to_string()
    }

    /// An option entity ID in PROJECT.
    fn option(id: &str, project: Option<i64>) -> EntityNew {
        EntityNew {
            id: id.into(),
            kind: "option".into(),
            home: Home::found(project, "a fixture"),
            title: None,
            status: None,
            body: None,
            priority: None,
            assignee: None,
            data: json!({"value": "100", "file": "settings.toml", "line": 3}),
            origin: Origin::Recorded,
            source: None,
        }
    }

    #[test]
    fn an_options_grant_allows_its_names_only() {
        let (_d, _p, mut conn) = db();
        let a = project(&mut conn, "a");
        let g = write(&mut conn, user(), |tx| {
            create_options(
                tx,
                Who::Profile("review".into()),
                What::OptionsGlobal,
                Some(vec!["fill-column".into(), "python-*".into()]),
                None,
            )
        })
        .unwrap();
        assert_eq!(g.names.as_deref().unwrap().len(), 2);
        assert_eq!(
            list(&conn, &Caller::user(), &Filter::default(), NOW).unwrap(),
            [g]
        );
        let me = agent(Some(a), "s1", Some("review"));
        let may = |conn: &Connection, caller: &Caller, var: &str| {
            let id = format!("option:global:{var}");
            options::may_write(conn, caller, at(&id, None), NOW)
        };
        for var in ["fill-column", "python-indent-offset", "python-"] {
            assert_eq!(may(&conn, &me, var), Ok(()), "{var}");
        }
        for var in ["fill-columns", "tab-width", "cython-x"] {
            assert_eq!(
                may(&conn, &me, var),
                Err(WriteError::Refused(options::NO_GRANT.into())),
                "{var}"
            );
        }
        // Its names match, but the deny-list wins.
        assert_eq!(
            may(&conn, &me, "python-mode-hook"),
            Err(WriteError::Refused(options::DENIED.into()))
        );
        // Another profile has nothing.
        let other = agent(Some(a), "s2", Some("build"));
        assert_eq!(
            may(&conn, &other, "fill-column"),
            Err(WriteError::Refused(options::NO_GRANT.into()))
        );
        // A mode section is still the global scope.
        let id = "option:global:mode/python-mode:python-indent-offset";
        assert_eq!(options::may_write(&conn, &me, at(id, None), NOW), Ok(()));
        // An expired grant is gone (NOW lies after it).
        let soon = write(&mut conn, user(), |tx| {
            let t = tx.at() + 60.0;
            create_options(tx, sid("s3"), What::OptionsGlobal, None, Some(t))
        })
        .unwrap();
        let later = soon.expires.unwrap() + 1.0;
        let s3 = agent(Some(a), "s3", None);
        let id = "option:global:tab-width";
        assert_eq!(
            options::may_write(&conn, &s3, at(id, None), later - 61.0),
            Ok(())
        );
        assert_eq!(
            options::may_write(&conn, &s3, at(id, None), later),
            Err(WriteError::Refused(options::NO_GRANT.into()))
        );
    }

    #[test]
    fn project_grant_covers_private_and_shared() {
        let (_d, _p, mut conn) = db();
        let (a, b) = (project(&mut conn, "a"), project(&mut conn, "b"));
        let (pa, pb) = (bare(&conn, a), bare(&conn, b));
        write(&mut conn, user(), |tx| {
            create_options(tx, Who::Project(a), What::OptionsProject, None, None)
        })
        .unwrap();
        // Every agent working in project a, in any session.
        for s in ["s1", "s2"] {
            let me = agent(Some(a), s, None);
            for id in [
                format!("option:private/{pa}:fill-column"),
                format!("option:shared/{pa}:fill-column"),
                format!("option:shared/{pa}:dir/src/:mode/c-mode:c-basic-offset"),
            ] {
                let t = at(&id, Some(a));
                assert_eq!(options::may_write(&conn, &me, t, NOW), Ok(()), "{id}");
            }
            // Not project b's, not the global file.
            for (id, p, why) in [
                (
                    format!("option:shared/{pb}:fill-column"),
                    Some(b),
                    options::NOT_ITS_PROJECT,
                ),
                (
                    "option:global:fill-column".to_string(),
                    None,
                    options::NO_GRANT,
                ),
            ] {
                let t = at(&id, p);
                assert_eq!(
                    options::may_write(&conn, &me, t, NOW),
                    Err(WriteError::Refused(why.into())),
                    "{id}"
                );
            }
        }
        // An agent of project b holds nothing from a's grant, even for b's own ids.
        let them = agent(Some(b), "s9", None);
        let id = format!("option:private/{pb}:fill-column");
        assert_eq!(
            options::may_write(&conn, &them, at(&id, Some(b)), NOW),
            Err(WriteError::Refused(options::NO_GRANT.into()))
        );
        // A retired project is no project: its agents' project grants cover nothing.
        let c = project(&mut conn, "c");
        let pc = bare(&conn, c);
        write(&mut conn, user(), |tx| {
            create_options(tx, sid("s8"), What::OptionsProject, None, None)
        })
        .unwrap();
        let old = agent(Some(c), "s8", None);
        let id = format!("option:private/{pc}:fill-column");
        let t = at(&id, Some(c));
        assert_eq!(options::may_write(&conn, &old, t, NOW), Ok(()));
        write(&mut conn, user(), |tx| entity::retire(tx, c)).unwrap();
        assert_eq!(
            options::may_write(&conn, &old, t, NOW),
            Err(WriteError::Refused(options::NOT_ITS_PROJECT.into()))
        );
    }

    #[test]
    fn options_grants_are_well_formed_and_open_no_reads() {
        let (_d, _p, mut conn) = db();
        let (a, b) = (project(&mut conn, "a"), project(&mut conn, "b"));
        let bad: Vec<(What, Access, Option<Vec<String>>)> = vec![
            (What::OptionsGlobal, Access::Read, None),
            (What::OptionsProject, Access::EditUserTasks, None),
            (What::All, Access::Options, None),
            (What::Project(b), Access::Options, None),
            (What::Project(b), Access::Read, Some(vec!["x".into()])),
            (What::OptionsGlobal, Access::Options, Some(vec![])),
            (
                What::OptionsGlobal,
                Access::Options,
                Some(vec!["a/b".into()]),
            ),
            (
                What::OptionsGlobal,
                Access::Options,
                Some(vec!["a b".into()]),
            ),
            (
                What::OptionsGlobal,
                Access::Options,
                Some(vec![String::new()]),
            ),
            (
                What::OptionsGlobal,
                Access::Options,
                Some(vec!["x".into(); 65]),
            ),
        ];
        for (what, access, names) in bad {
            let label = format!("{what} {} {names:?}", access.as_str());
            let got = write(&mut conn, user(), |tx| {
                create_with(
                    tx,
                    Who::Project(a),
                    what,
                    access,
                    Extras {
                        names,
                        ..Extras::default()
                    },
                    None,
                )
            });
            assert!(matches!(got, Err(WriteError::Refused(_))), "{label}");
        }
        let g = write(&mut conn, user(), |tx| {
            create_options(
                tx,
                Who::Project(a),
                What::OptionsGlobal,
                Some(vec!["*".into()]),
                None,
            )
        })
        .unwrap();
        let h = write(&mut conn, user(), |tx| {
            create_options(tx, Who::Project(a), What::OptionsProject, None, None)
        })
        .unwrap();
        let r = write(&mut conn, user(), |tx| {
            create(tx, Who::Project(b), What::Project(a), Access::Read, None)
        })
        .unwrap();
        let title = |id: &str| entity::by_id(&conn, id).unwrap().unwrap().title.unwrap();
        assert_eq!(
            title(&g.id),
            format!("project:{a} may change settings options:global (*)")
        );
        assert_eq!(
            title(&h.id),
            format!("project:{a} may change settings options:project")
        );
        assert_eq!(title(&r.id), format!("project:{b} may read project:{a}"));
        // Ids take 8 base36 digits of a hash (a 1 in 36^6 chance per id of six leading zeros).
        for id in [&g.id, &h.id, &r.id] {
            assert!(!id.starts_with("grant:000000"), "{id}");
        }
        assert_eq!(What::parse(&g.what.to_string()), Some(What::OptionsGlobal));
        assert_eq!(What::parse("options:project"), Some(What::OptionsProject));
        assert_eq!(Access::parse("options"), Some(Access::Options));
        // A row that does not fit opens nothing: an options access on a project, names on a read grant.
        for (i, data) in [
            json!({"who": {"project": a}, "what": {"project": b}, "access": "options"}),
            json!({"who": {"project": a}, "what": {"project": b}, "access": "read", "names": ["x"]}),
            json!({"who": {"project": a}, "what": "options:global", "access": "options", "names": ["a/b"]}),
            json!({"who": {"project": a}, "what": "options:global", "access": "options", "names": "x"}),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(parse(i as i64, "grant:x".into(), Some("active".into()), &data.to_string()), None);
        }
        // An options grant reads nothing: the agent's scope is still its own project.
        let me = agent(Some(a), "s1", None);
        let scope = crate::scope::for_caller(&conn, &me, NOW).unwrap();
        assert_eq!(scope.allows(Some(b)), Seen::Hidden);
        assert_eq!(scope.allows(Some(a)), Seen::Full);
    }

    #[test]
    fn a_read_grant_names_a_project() {
        let (_d, _p, mut conn) = db();
        let a = project(&mut conn, "a");
        let t = task(&mut conn, user(), a, "one");
        let err = write(&mut conn, user(), |tx| {
            create(tx, Who::Project(a), What::Task(t), Access::Read, None)
        });
        assert!(matches!(err, Err(WriteError::Refused(_))));
        for (who, what) in [
            (Who::Project(a + 100), What::Project(a)),
            (Who::Project(a), What::Project(t)),
            (Who::Profile(" ".into()), What::All),
        ] {
            let err = write(&mut conn, user(), |tx| {
                create(tx, who, what, Access::Read, None)
            });
            assert!(matches!(err, Err(WriteError::Refused(_))));
        }
        let past = write(&mut conn, user(), |tx| {
            create(tx, Who::Project(a), What::All, Access::Read, Some(1.0))
        });
        assert!(matches!(past, Err(WriteError::Refused(_))));
        assert_eq!(
            Who::parse("profile:review"),
            Some(Who::Profile("review".into()))
        );
        assert_eq!(
            Who::parse(&Who::Project(4).to_string()),
            Some(Who::Project(4))
        );
        assert_eq!(What::parse("*"), Some(What::All));
        assert_eq!(What::parse("task:9"), Some(What::Task(9)));
        assert_eq!(Who::parse("everyone"), None);
    }

    #[test]
    fn edit_records_grants_open_a_project_to_the_named_agents_only() {
        let (_d, _p, mut conn) = db();
        let (a, b) = (project(&mut conn, "a"), project(&mut conn, "b"));
        let actors = |ids: &[&str]| ids.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let me = actors(&["ext:claude:7", "s1"]);
        let other = actors(&["ext:codex:9"]);
        let may = |conn: &Connection, who: &[String], p: i64| {
            may_edit_records(conn, who, Some(p), NOW).unwrap()
        };
        assert!(!may(&conn, &me, a));
        grant_access(
            &mut conn,
            Who::Agent("ext:claude:7-ab".into()),
            What::Project(a),
        );
        assert!(may(&conn, &me, a));
        assert!(!may(&conn, &me, b) && !may(&conn, &other, a));
        assert!(!may(&conn, &actors(&["ext:claude:77"]), a));
        grant_access(&mut conn, Who::Kind("codex".into()), What::All);
        assert!(may(&conn, &other, b));
        grant_access(&mut conn, Who::Session("s2".into()), What::All);
        assert!(may(&conn, &actors(&["s2"]), b));
        assert!(!may(&conn, &actors(&["s3"]), b));
    }

    fn grant_access(conn: &mut Connection, who: Who, what: What) {
        write(conn, user(), |tx| {
            create(tx, who, what, Access::EditRecords, None)
        })
        .unwrap();
    }

    #[test]
    fn edit_grants_open_a_task_or_a_project_never_another_project() {
        let (_d, _p, mut conn) = db();
        let (a, b) = (project(&mut conn, "a"), project(&mut conn, "b"));
        let t1 = task(&mut conn, user(), a, "one");
        let t2 = task(&mut conn, user(), a, "two");
        let tb = task(&mut conn, user(), b, "three");
        let me = agent(Some(a), "s1", None);
        assert!(!may_edit_user_task(&conn, &me, t1, NOW).unwrap());
        write(&mut conn, user(), |tx| {
            create(
                tx,
                Who::Session("s1".into()),
                What::Task(t1),
                Access::EditUserTasks,
                None,
            )
        })
        .unwrap();
        assert!(may_edit_user_task(&conn, &me, t1, NOW).unwrap());
        assert!(!may_edit_user_task(&conn, &me, t2, NOW).unwrap());
        // A read grant is not an edit grant.
        write(&mut conn, user(), |tx| {
            create(tx, Who::Project(a), What::Project(a), Access::Read, None)
        })
        .unwrap();
        assert!(!may_edit_user_task(&conn, &me, t2, NOW).unwrap());
        write(&mut conn, user(), |tx| {
            create(tx, Who::Project(a), What::All, Access::EditUserTasks, None)
        })
        .unwrap();
        assert!(may_edit_user_task(&conn, &me, t2, NOW).unwrap());
        // `*` still never reaches a task of another project.
        assert!(!may_edit_user_task(&conn, &me, tb, NOW).unwrap());
        assert!(may_edit_user_task(&conn, &Caller::user(), tb, NOW).unwrap());
    }

    fn ext(project: Option<i64>, kind: &str) -> Caller {
        Caller {
            class: Class::Ext,
            actor: format!("ext:{kind}:42-ab"),
            session: Some(format!("ext:{kind}:42-ab")),
            profile: None,
            job: None,
            project,
        }
    }

    fn parent(conn: &mut Connection, src: i64, dst: i64) {
        write(conn, user(), |tx| {
            urdr::graph::link::add(tx, src, "parent_of", dst, None, Origin::Recorded, None)
        })
        .unwrap();
    }

    fn plan_entity(conn: &mut Connection, project: i64) -> (i64, String) {
        let e = write(conn, user(), |tx| {
            entity::create(
                tx,
                EntityNew {
                    id: "plan:a-00001".into(),
                    kind: "plan".into(),
                    home: Home::project(project),
                    title: Some("p".into()),
                    status: Some("open".into()),
                    body: None,
                    priority: None,
                    assignee: None,
                    data: json!({}),
                    origin: Origin::Recorded,
                    source: None,
                },
            )
        })
        .unwrap();
        (e.n, e.id)
    }

    fn grant_ops(conn: &mut Connection, who: Who, what: What, ops: &[&str]) -> Grant {
        let ops: Vec<String> = ops.iter().map(|o| (*o).to_owned()).collect();
        write(conn, user(), |tx| {
            create_task_write(tx, who, what, ops, None)
        })
        .unwrap()
    }

    #[test]
    fn task_write_grants_are_per_operation_per_scope_and_fail_closed() {
        let (_d, _p, mut conn) = db();
        conn.execute_batch("create table if not exists meta (key text primary key, value text)")
            .unwrap();
        let (a, b) = (project(&mut conn, "a"), project(&mut conn, "b"));
        let t1 = task(&mut conn, user(), a, "one");
        let t2 = task(&mut conn, user(), a, "two");
        let child = task(&mut conn, user(), a, "child");
        let tb = task(&mut conn, user(), b, "three");
        let (plan, plan_id) = plan_entity(&mut conn, a);
        let tp = task(&mut conn, user(), a, "planned");
        parent(&mut conn, t2, child);
        parent(&mut conn, plan, tp);
        let me = ext(Some(a), "claude");
        let may = |conn: &Connection, c: &Caller, t: i64, ops: &[&str]| {
            // "only I close my tasks" off: unset is on (fail closed), which makes status.done grants inert
            may_write_task(
                conn,
                c,
                &crate::tracker::CloseRule::fixed(false),
                t,
                ops,
                NOW,
            )
            .unwrap()
        };
        // no grant: nothing, for any op
        assert!(!may(&conn, &me, t1, &["note"]));
        assert!(may(&conn, &Caller::user(), tb, &["status.done"]));
        // a kind, on a project: the ops it names, in that project only
        grant_ops(
            &mut conn,
            Who::Kind("claude".into()),
            What::Project(a),
            &["update.title", "status.in-review"],
        );
        assert!(may(&conn, &me, t1, &["update.title"]));
        assert!(may(&conn, &me, t1, &["update.title", "status.in-review"]));
        assert!(!may(&conn, &me, t1, &["update.body"]));
        assert!(!may(&conn, &me, t1, &["update.title", "note"]));
        assert!(!may(&conn, &me, t1, &["status.done"]));
        assert!(!may(&conn, &me, tb, &["update.title"]));
        assert!(!may(&conn, &ext(Some(a), "codex"), t1, &["update.title"]));
        assert!(!may(
            &conn,
            &agent(Some(a), "claude", None),
            t1,
            &["update.title"]
        ));
        // any outside agent, on a task: it and its descendants
        grant_ops(&mut conn, Who::AnyOutside, What::Task(t2), &["note"]);
        assert!(may(&conn, &ext(None, "codex"), t2, &["note"]));
        assert!(may(&conn, &ext(None, "codex"), child, &["note"]));
        assert!(!may(&conn, &ext(None, "codex"), t1, &["note"]));
        assert!(!may(&conn, &agent(Some(a), "s", None), t2, &["note"]));
        // one agent, on a plan: the tasks under it, and a project grant of another project reaches across
        grant_ops(
            &mut conn,
            Who::Agent("s1".into()),
            What::Plan(plan_id.clone()),
            &["status.done"],
        );
        let s1 = agent(Some(b), "s1", None);
        assert!(may(&conn, &s1, tp, &["status.done"]));
        assert!(!may(&conn, &s1, t1, &["status.done"]));
        grant_ops(
            &mut conn,
            Who::Session("s1".into()),
            What::Project(a),
            &["link"],
        );
        assert!(may(&conn, &s1, t1, &["link"]));
        assert!(!may(&conn, &s1, tb, &["link"]));
        // an agent lists only the grants that are its own
        let mine = list(&conn, &me, &Filter::default(), NOW).unwrap();
        assert_eq!(mine.len(), 2, "{mine:?}");
        assert!(mine.iter().all(|g| g.access == Access::TaskWrite));
    }

    #[test]
    fn task_write_grants_expire_revoke_edit_and_never_name_parked() {
        let (_d, _p, mut conn) = db();
        let a = project(&mut conn, "a");
        let t = task(&mut conn, user(), a, "one");
        let me = ext(Some(a), "claude");
        let g = write(&mut conn, user(), |tx| {
            create_task_write(
                tx,
                Who::AnyOutside,
                What::Project(a),
                vec!["note".into()],
                Some(NOW + 100.0),
            )
        })
        .unwrap();
        let rule = crate::tracker::CloseRule::default();
        assert!(may_write_task(&conn, &me, &rule, t, &["note"], NOW).unwrap());
        assert!(!may_write_task(&conn, &me, &rule, t, &["note"], NOW + 200.0).unwrap());
        // edit: new ops, the expiry cleared
        assert!(
            write(&mut conn, user(), |tx| edit(
                tx,
                &g.id,
                Some(vec!["claim".into()]),
                Some(None)
            ))
            .unwrap()
        );
        assert!(!may_write_task(&conn, &me, &rule, t, &["note"], NOW).unwrap());
        assert!(may_write_task(&conn, &me, &rule, t, &["claim"], NOW + 200.0).unwrap());
        // an expiry in the past is refused, as at the grant
        let past = write(&mut conn, user(), |tx| {
            edit(tx, &g.id, None, Some(Some(1.0)))
        });
        assert!(matches!(past, Err(WriteError::Refused(_))));
        // an agent or an outside caller edits, revokes and creates nothing
        for meta in [
            TxMeta::new("agent:s", Class::Agent, "test"),
            TxMeta::new("ext:claude:1", Class::Ext, "test"),
        ] {
            let m = meta.clone();
            assert!(
                write(&mut conn, m, |tx| edit(
                    tx,
                    &g.id,
                    Some(vec!["note".into()]),
                    None
                ))
                .is_err()
            );
            let m = meta.clone();
            assert!(write(&mut conn, m, |tx| revoke(tx, &g.id)).is_err());
            assert!(
                write(&mut conn, meta, |tx| {
                    create_task_write(
                        tx,
                        Who::AnyOutside,
                        What::Project(a),
                        vec!["note".into()],
                        None,
                    )
                })
                .is_err()
            );
        }
        assert!(write(&mut conn, user(), |tx| revoke(tx, &g.id)).unwrap());
        assert!(!may_write_task(&conn, &me, &rule, t, &["claim"], NOW).unwrap());
        // refused at the grant: parked, an unknown op, no ops, every project, a read grant with ops
        for (what, ops) in [
            (What::Project(a), vec!["status.parked"]),
            (What::Project(a), vec!["status.nonsense"]),
            (What::Project(a), vec!["delete"]),
            (What::Project(a), vec![]),
            (What::Project(a), vec!["note", "note"]),
            (What::All, vec!["note"]),
        ] {
            let ops: Vec<String> = ops.into_iter().map(String::from).collect();
            let got = write(&mut conn, user(), |tx| {
                create_task_write(tx, Who::AnyOutside, what.clone(), ops, None)
            });
            assert!(matches!(got, Err(WriteError::Refused(_))), "{what:?}");
        }
        let got = write(&mut conn, user(), |tx| {
            create(tx, Who::AnyOutside, What::Project(a), Access::Read, None)
        });
        assert!(matches!(got, Err(WriteError::Refused(_))));
        let got = write(&mut conn, user(), |tx| {
            edit(tx, &g.id, Some(vec!["status.parked".into()]), None)
        });
        assert!(!got.unwrap()); // revoked: nothing to edit
        let live = write(&mut conn, user(), |tx| {
            create_task_write(
                tx,
                Who::AnyOutside,
                What::Project(a),
                vec!["note".into()],
                None,
            )
        })
        .unwrap();
        let got = write(&mut conn, user(), |tx| {
            edit(tx, &live.id, Some(vec!["status.parked".into()]), None)
        });
        assert!(matches!(got, Err(WriteError::Refused(_))));
    }

    #[test]
    fn only_user_closes_makes_status_done_grants_inert() {
        let (_d, _p, mut conn) = db();
        let a = project(&mut conn, "a");
        let t = task(&mut conn, user(), a, "one");
        let me = ext(Some(a), "claude");
        grant_ops(
            &mut conn,
            Who::AnyOutside,
            What::Project(a),
            &["status.done", "note"],
        );
        // unset is on (fail closed): the grant counts only while the setting is off
        use crate::tracker::CloseRule;
        let may =
            |rule: &CloseRule, ops: &[&str]| may_write_task(&conn, &me, rule, t, ops, NOW).unwrap();
        assert!(!may(&CloseRule::default(), &["status.done"]));
        assert!(may(&CloseRule::fixed(false), &["status.done"]));
        let on = CloseRule::fixed(true);
        assert!(!may(&on, &["status.done"]));
        assert!(!may(&on, &["status.done", "note"]));
        assert!(may(&on, &["note"]));
    }

    #[test]
    fn task_write_who_and_what_forms_round_trip() {
        for w in [
            "agent:s1",
            "kind:claude",
            "any-outside",
            "project:3",
            "session:x",
        ] {
            assert_eq!(Who::parse(w).unwrap().to_string(), w);
        }
        assert_eq!(
            What::parse("plan:a-00001"),
            Some(What::Plan("plan:a-00001".into()))
        );
        assert_eq!(
            What::Plan("plan:a-00001".into()).to_string(),
            "plan:a-00001"
        );
        assert_eq!(Access::parse("task-write"), Some(Access::TaskWrite));
        for w in [
            Who::Agent("s".into()),
            Who::Kind("k".into()),
            Who::AnyOutside,
        ] {
            assert_eq!(Who::from_json(&w.to_json()), Some(w));
        }
        assert!(
            op_ok("status.done") && op_ok("claim") && !op_ok("status.parked") && !op_ok("status.")
        );
    }
}
