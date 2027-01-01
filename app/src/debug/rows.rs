//! The rows of the Run and Debug view, from what the hub answered. No state and no drawing: the same data gives the
//! same rows, and the work is one pass over the data.

use runstav::methods::debug::{
    DebugChild, DebugConfig, DebugDataBreakpoints, DebugExceptionFilter, DebugFunctionPoint,
    DebugProcess, DebugScope, DebugSession,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash, Hasher};

/// How deep a variable opens: an adapter can give a child that holds itself.
const DEPTH: u32 = 12;

tafl::model! {
    /// One row of the view. KIND: `section`, `config`, `frame`, `scope`, `var`, `watch`, `filter`, `fn`, `bp`, `line`,
    /// `choice`, `process`, `none`.
    pub struct DebugRow {
        pub id: u64,
        pub kind: String,
        pub name: String,
        /// A variable's or a watch's value, a configuration's type, a frame's file and line.
        pub value: String,
        pub depth: u32,
        /// The children's reference of a variable or a scope; the id of a frame or a breakpoint; a watch's number.
        pub num: i64,
        /// A file, a configuration's id, a section's key.
        pub path: String,
        pub line: u32,
        pub open: bool,
        /// The selected frame.
        pub current: bool,
        /// A variable or a scope that has children.
        pub more: bool,
        /// A variable's place in the program's memory, a frame's place in its machine code, a configuration's adapter
        /// that drgnx can install; empty: none.
        pub memory: String,
        /// The row is marked or under the pointer: a variable shows its buttons.
        pub lit: bool,
        /// The column of a breakpoint of a part of a line; 0: none.
        pub column: u32,
    }
}

/// A breakpoint of a file.
#[derive(Clone, Debug, PartialEq)]
pub struct Point {
    pub id: u64,
    pub line: u32,
    /// A breakpoint at a part of the line: its column, in characters from 1.
    pub column: Option<u32>,
    pub enabled: bool,
    /// Empty: none.
    pub condition: String,
    pub log: String,
    pub hit: String,
    /// The breakpoint that it waits for.
    pub after: Option<u64>,
    /// No session stopped on that one yet.
    pub waiting: bool,
}

/// Something a start asks before it runs.
#[derive(Clone, Debug, PartialEq)]
pub enum Need {
    /// The folder is not trusted: its configurations run programs.
    Trust,
    /// `${input:ID}`: typed, or one of OPTIONS.
    Input {
        id: String,
        title: String,
        default: String,
        options: Vec<String>,
        password: bool,
    },
    /// The process to attach to.
    Process,
}

/// The needs of `debug/start`'s answer; a form this drgnx does not know is left out.
pub fn needs(told: &Value) -> Vec<Need> {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    if told == "trust" {
        return vec![Need::Trust];
    }
    told.as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| {
            if n == "pickProcess" {
                return Some(Need::Process);
            }
            let i = n.get("input")?;
            let id = text(&i["id"]);
            let title = Some(text(&i["description"])).filter(|d| !d.is_empty());
            Some(Need::Input {
                title: title.unwrap_or_else(|| id.clone()),
                default: text(&i["default"]),
                options: i["options"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(text)
                    .collect(),
                password: i["password"] == true,
                id,
            })
        })
        .collect()
}

/// A start that waits for the user's answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ask {
    pub needs: Vec<Need>,
    /// The need that is asked now.
    pub at: usize,
    /// The answers so far: the input's id and its value.
    pub answers: Vec<(String, String)>,
    /// What the process picker offers.
    pub processes: Vec<DebugProcess>,
}

impl Ask {
    pub fn now(&self) -> Option<&Need> {
        self.needs.get(self.at)
    }

    /// VALUE answers the need that is asked now. True when nothing is left to ask.
    pub fn answer(&mut self, value: String) -> bool {
        match self.now() {
            Some(Need::Input { id, .. }) => self.answers.push((id.clone(), value)),
            Some(Need::Process) => self.answers.push(("pickProcess".to_owned(), value)),
            Some(Need::Trust) | None => {}
        }
        self.at += 1;
        self.at >= self.needs.len()
    }
}

/// What the rows are made of.
#[derive(Default)]
pub struct Data {
    pub configs: Vec<DebugConfig>,
    pub sessions: Vec<DebugSession>,
    pub watches: Vec<String>,
    /// Each watch's value at this stop.
    pub watched: BTreeMap<String, String>,
    /// The children's reference of each watch whose value has fields.
    pub watch_refs: BTreeMap<String, i64>,
    /// The lists whose last page came.
    pub complete: BTreeSet<i64>,
    /// The variables that are open, by their reference, and the children read so far.
    pub open: BTreeSet<i64>,
    pub children: BTreeMap<i64, Vec<DebugChild>>,
    pub breakpoints: BTreeMap<String, Vec<Point>>,
    /// The probes, and what an agent found (`probes.rs`).
    pub probes: super::probes::Probes,
    /// Where the adapter can stop on a line that has a breakpoint (`dots.rs`).
    pub places: BTreeMap<(String, u32), Vec<u32>>,
    /// The word at each breakpoint of a part of a line.
    pub words: BTreeMap<u64, String>,
    /// The instruction breakpoints of a session (`machine.rs`).
    pub instructions: super::machine::Instrs,
    /// The output of each session (`console.rs`).
    pub logs: super::console::Logs,
    pub folded: BTreeSet<String>,
    pub functions: Vec<DebugFunctionPoint>,
    pub filters: Vec<DebugExceptionFilter>,
    /// What the adapter of a running session said of a breakpoint, by its id.
    pub said: BTreeMap<u64, String>,
    /// The data breakpoints of a session: its id, and the id and the words of each.
    pub on_change: (String, Vec<(String, String)>),
    /// The session that the user picked among several; empty: the first stopped one.
    pub picked: String,
    /// The recorded runs of the project, newest first, as `debug/runs/list` gave them.
    pub runs: Vec<Value>,
    /// The run whose stops show, and the stops.
    pub run_stops: Option<(String, Vec<Value>)>,
    /// A start that waits for an answer: the rows are its choices.
    pub asking: Option<Ask>,
    /// The filter looks: all that is loaded shows open, whatever the user closed.
    pub wide: bool,
}

impl Data {
    fn scope(&self, reference: i64) -> Option<&DebugScope> {
        let stop = self.session()?.stop.as_ref()?;
        stop.scopes.iter().find(|s| s.reference == reference)
    }

    /// How many children of the list REFERENCE are held.
    pub fn held(&self, reference: i64) -> usize {
        let first = self.scope(reference).filter(|s| !s.expensive);
        let after = self.children.get(&reference).map_or(0, Vec::len);
        first.map_or(0, |s| s.variables.len()) + after
    }

    /// Whether the state itself carries the first page of the list REFERENCE.
    pub fn in_state(&self, reference: i64) -> bool {
        self.scope(reference).is_some_and(|s| !s.expensive)
    }

    /// The session the view shows: the first stopped one, else the first.
    pub fn session(&self) -> Option<&DebugSession> {
        let picked = self.sessions.iter().find(|s| s.id == self.picked);
        let stopped = || self.sessions.iter().find(|s| s.stop.is_some());
        picked.or_else(stopped).or_else(|| self.sessions.first())
    }

    pub fn note_data(&mut self, list: &DebugDataBreakpoints) {
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        let held = list.breakpoints.iter();
        let held = held.map(|b| (text(&b["data_id"]), text(&b["description"])));
        self.on_change = (list.session.clone(), held.collect());
    }

    /// LINE in the console of the session that shows.
    pub fn say(&mut self, line: String) {
        let session = self.session().map(|s| s.id.clone()).unwrap_or_default();
        self.logs
            .push(&session, super::console::Said::own(line), false);
    }
}

pub(super) fn row(kind: &str, key: impl Hash, name: &str) -> DebugRow {
    let mut hash = DefaultHasher::new();
    kind.hash(&mut hash);
    key.hash(&mut hash);
    DebugRow {
        id: hash.finish(),
        kind: kind.to_owned(),
        name: name.to_owned(),
        value: String::new(),
        depth: 0,
        num: 0,
        path: String::new(),
        line: 0,
        open: false,
        current: false,
        more: false,
        memory: String::new(),
        lit: false,
        column: 0,
    }
}

/// A section's head; true when its rows follow.
pub(super) fn section(data: &Data, out: &mut Vec<DebugRow>, key: &str, title: &str) -> bool {
    let mut r = row("section", key, title);
    r.path = key.to_owned();
    r.open = data.wide || !data.folded.contains(key);
    let open = r.open;
    out.push(r);
    open
}

/// The children of one page of `debug/children`.
pub(super) const PAGE: usize = 100;

/// The row that asks for more of the list REFERENCE, when the SHOWN ones fill their pages.
fn more(data: &Data, out: &mut Vec<DebugRow>, reference: i64, shown: usize, depth: u32) {
    if shown > 0 && shown.is_multiple_of(PAGE) && !data.complete.contains(&reference) {
        let mut r = row("more", reference, "Show more");
        r.num = reference;
        r.depth = depth;
        out.push(r);
    }
}

fn variables(data: &Data, out: &mut Vec<DebugRow>, under: u64, list: &[DebugChild], depth: u32) {
    for child in list {
        let mut r = row("var", (under, &child.name), &child.name);
        r.value = child.value.clone();
        // how the adapter says it, for a copy and a watch
        r.path = child.expr.clone().unwrap_or_else(|| child.name.clone());
        r.depth = depth;
        r.num = child.reference.unwrap_or(0);
        r.memory = child.memory.clone().unwrap_or_default();
        r.more = r.num > 0 && depth < DEPTH;
        let loaded = data.wide && data.children.contains_key(&r.num);
        r.open = r.more && (loaded || data.open.contains(&r.num));
        let (id, open, num) = (r.id, r.open, r.num);
        out.push(r);
        if open && let Some(inner) = data.children.get(&num) {
            variables(data, out, id, inner, depth + 1);
            more(data, out, num, inner.len(), depth + 1);
        }
    }
}

/// "after main.rs 12" for a breakpoint that waits for one there, and that it is ready once the program stopped there.
fn waits_words(data: &Data, p: &Point) -> Option<String> {
    let on = p.after?;
    let mut all = data.breakpoints.iter();
    let (path, line) = all.find_map(|(path, list)| {
        let found = list.iter().find(|x| x.id == on)?;
        Some((path, found.line))
    })?;
    let ready = if p.waiting { "" } else { ", ready" };
    Some(format!("after {} {line}{ready}", file_name(path)))
}

pub(super) fn file_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, n)| n)
}

/// What makes a breakpoint stop or print, in words; none for a plain one. Its line stands at the row's end.
fn said(p: &Point) -> String {
    let parts = [("if ", &p.condition), ("hits ", &p.hit), ("log: ", &p.log)];
    let parts = parts.into_iter().filter(|(_, text)| !text.is_empty());
    let words: Vec<String> = parts
        .map(|(before, text)| format!("{before}{text}"))
        .collect();
    words.join(" \u{b7} ")
}

/// The choices of the need that is asked now.
fn choices(ask: &Ask) -> Vec<DebugRow> {
    match ask.now() {
        Some(Need::Input { options, .. }) => options
            .iter()
            .enumerate()
            .map(|(i, option)| {
                let mut r = row("choice", (ask.at, i), option);
                r.path = option.clone();
                r
            })
            .collect(),
        Some(Need::Process) => ask
            .processes
            .iter()
            .map(|p| {
                let mut r = row("process", p.pid, &p.name);
                r.path = p.pid.to_string();
                r.value = format!("{} \u{b7} {}", p.pid, p.command);
                r
            })
            .collect(),
        Some(Need::Trust) | None => Vec::new(),
    }
}

/// The recorded runs; the open one has its stops under it.
fn runs(data: &Data, out: &mut Vec<DebugRow>) {
    if !section(data, out, "runs", "Recorded Runs") {
        return;
    }
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    for run in &data.runs {
        let id = text(&run["id"]);
        let mut r = row("run", &id, &text(&run["name"]));
        let outcome = text(&run["outcome"]);
        r.value = format!("{} stops", run["stops"].as_u64().unwrap_or(0));
        if !outcome.is_empty() {
            r.value.push_str(&format!(" \u{b7} {outcome}"));
        }
        r.current = run["pinned"] == true;
        r.more = true;
        let stops = data.run_stops.as_ref().filter(|(open, _)| *open == id);
        r.open = stops.is_some();
        r.path = id.clone();
        out.push(r);
        for stop in stops.iter().flat_map(|(_, s)| s) {
            let index = stop["index"].as_i64().unwrap_or(0);
            let mut r = row("stop", (&id, index), &text(&stop["reason"]));
            let path = text(&stop["path"]);
            r.line = u32::try_from(stop["line"].as_u64().unwrap_or(0)).unwrap_or(0);
            r.value = format!("{}:{}", file_name(&path), r.line);
            r.num = index;
            r.memory = path;
            r.path = id.clone();
            out.push(r);
        }
    }
}

pub fn plan(data: &Data) -> Vec<DebugRow> {
    if let Some(ask) = &data.asking {
        return choices(ask);
    }
    let mut out = Vec::new();
    let session = data.session();
    if data.sessions.len() > 1 && section(data, &mut out, "sessions", "Sessions") {
        for s in &data.sessions {
            let mut r = row("session", &s.id, &s.name);
            r.path = s.id.clone();
            r.value = s.state.clone();
            r.current = session.is_some_and(|x| x.id == s.id);
            out.push(r);
        }
    }
    let (configs, title) = match session {
        None => ("configs", "Configurations"),
        Some(_) => ("start-more", "Start another"),
    };
    if section(data, &mut out, configs, title) {
        for c in &data.configs {
            let mut r = row("config", &c.id, &c.name);
            r.path = c.id.clone();
            r.value = c.ty.clone();
            // an adapter that is not here: drgnx installs it, or the command says how
            if let Some(m) = &c.missing {
                r.value = format!("needs {}", m.name);
                if matches!(m.install.as_str(), "download" | "pip") {
                    r.memory = m.adapter.clone();
                } else if let Some(command) = &m.command {
                    r.value = format!("needs {}: {command}", m.name);
                }
            }
            out.push(r);
        }
        if data.configs.is_empty() {
            out.push(row("none", "configs", "No configuration for this project."));
        }
    }
    super::stop::exception(data, &mut out);
    super::probes::investigation(&data.probes, data, &mut out);
    if let Some(stop) = session.and_then(|s| s.stop.as_ref())
        && section(data, &mut out, "variables", "Variables")
    {
        for scope in &stop.scopes {
            let mut r = row("scope", &scope.name, &scope.name);
            r.num = scope.reference;
            r.more = true;
            // an expensive scope opens when the user asks for it, the others are closed by the user
            r.open = if scope.expensive {
                let loaded = data.wide && data.children.contains_key(&scope.reference);
                loaded || data.open.contains(&scope.reference)
            } else {
                data.wide || !data.folded.contains(&scope.name)
            };
            r.path = scope.name.clone();
            let (id, open) = (r.id, r.open);
            out.push(r);
            if open {
                // a scope that was not expensive came with its first page; what was asked on top is in `children`
                let first = match scope.expensive {
                    true => &[][..],
                    false => &scope.variables[..],
                };
                let after = data.children.get(&scope.reference);
                let after = after.map_or(&[][..], Vec::as_slice);
                variables(data, &mut out, id, first, 1);
                variables(data, &mut out, id, after, 1);
                let shown = first.len() + after.len();
                more(data, &mut out, scope.reference, shown, 1);
            }
        }
    }
    if section(data, &mut out, "watch", "Watch") {
        for (i, expr) in data.watches.iter().enumerate() {
            let mut r = row("watch", (i, expr), expr);
            r.num = i64::try_from(i).unwrap_or(0);
            r.value = data.watched.get(expr).cloned().unwrap_or_default();
            let Some(&reference) = data.watch_refs.get(expr) else {
                out.push(r);
                continue;
            };
            r.path = reference.to_string();
            r.more = true;
            let loaded = data.wide && data.children.contains_key(&reference);
            r.open = loaded || data.open.contains(&reference);
            let (id, open) = (r.id, r.open);
            out.push(r);
            if open && let Some(inner) = data.children.get(&reference) {
                variables(data, &mut out, id, inner, 1);
                more(data, &mut out, reference, inner.len(), 1);
            }
        }
    }
    super::probes::probe_rows(data, &mut out);
    if let Some(stop) = session.and_then(|s| s.stop.as_ref())
        && section(data, &mut out, "stack", "Call Stack")
    {
        let mut frames = Vec::new();
        for f in &stop.frames {
            let mut r = row("frame", f.id, &f.name);
            r.num = f.id;
            r.path = f.path.clone().unwrap_or_default();
            r.line = f.line;
            // a frame whose code is no file has only its line
            r.value = match &f.path {
                Some(_) => format!("{}:{}", file_name(&r.path), f.line),
                None => format!("line {}", f.line),
            };
            r.current = f.id == stop.frame;
            r.memory = f.instruction.clone().unwrap_or_default();
            frames.push(r);
        }
        out.extend(super::stop::stack(stop, frames, &data.folded, data.wide));
    }
    if section(data, &mut out, "breakpoints", "Breakpoints") {
        for (i, f) in data.filters.iter().enumerate() {
            let mut r = row("filter", (&f.adapter, &f.filter), &f.label);
            r.num = i64::try_from(i).unwrap_or(0);
            r.current = f.on;
            r.open = f.takes_condition;
            r.value = f.condition.clone().unwrap_or_default();
            out.push(r);
        }
        let (of, on_change) = &data.on_change;
        if session.is_some_and(|s| s.id == *of) {
            for (id, words) in on_change {
                let mut r = row("data", id, words);
                r.path = id.clone();
                r.value = "stops when it changes".to_owned();
                out.push(r);
            }
        }
        for (i, f) in data.functions.iter().enumerate() {
            let mut r = row("fn", &f.name, &f.name);
            r.num = i64::try_from(i).unwrap_or(0);
            r.value = f.condition.clone().unwrap_or_default();
            out.push(r);
        }
        for (path, points) in &data.breakpoints {
            for p in points {
                let mut r = row("bp", p.id, file_name(path));
                r.num = i64::try_from(p.id).unwrap_or(0);
                r.path = path.clone();
                r.line = p.line;
                r.column = p.column.unwrap_or(0);
                let after = waits_words(data, p).unwrap_or_default();
                let why = data.said.get(&p.id).filter(|_| session.is_some());
                let why = why.map_or("", String::as_str);
                let word = data.words.get(&p.id).map_or("", String::as_str);
                r.value = [word, after.as_str(), &said(p), why]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" \u{b7} ");
                r.current = p.enabled;
                // the row's glyph is the clock
                r.more = p.waiting && p.after.is_some();
                out.push(r);
            }
        }
        for p in super::machine::shown(data) {
            let mut r = row("ibp", p.n, &p.address);
            r.num = i64::try_from(p.n).unwrap_or(0);
            out.push(r);
        }
    }
    if session.is_none() && !data.runs.is_empty() {
        runs(data, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use runstav::methods::debug::{DebugStackFrame, DebugStop};

    fn child(name: &str, reference: Option<i64>) -> DebugChild {
        DebugChild {
            name: name.to_owned(),
            value: "1".to_owned(),
            ty: None,
            reference,
            memory: None,
            expr: None,
        }
    }

    fn stopped() -> Data {
        let stop = DebugStop {
            epoch: 1,
            thread: 1,
            frame: 7,
            frames: vec![DebugStackFrame {
                id: 7,
                name: "main".to_owned(),
                path: Some("/p/a.py".to_owned()),
                line: 3,
                instruction: None,
                source: None,
            }],
            scopes: vec![DebugScope {
                name: "Locals".to_owned(),
                reference: 100,
                expensive: false,
                variables: vec![child("x", Some(5))],
            }],
            ..DebugStop::default()
        };
        Data {
            sessions: vec![DebugSession {
                stop: Some(stop),
                ..DebugSession::default()
            }],
            ..Data::default()
        }
    }

    fn names(data: &Data) -> Vec<String> {
        plan(data).into_iter().map(|r| r.name).collect()
    }

    /// Catches: a conditional breakpoint or a logpoint that looks like a plain one.
    #[test]
    fn a_breakpoint_says_its_condition_and_message() {
        let point = |condition: &str, log: &str| Point {
            column: None,
            id: 1,
            line: 4,
            enabled: true,
            condition: condition.to_owned(),
            log: log.to_owned(),
            hit: String::new(),
            after: None,
            waiting: false,
        };
        assert_eq!(said(&point("", "")), "");
        assert_eq!(said(&point("x > 1", "")), "if x > 1");
        assert_eq!(said(&point("", "at {x}")), "log: at {x}");
        assert_eq!(said(&point("x", "y")), "if x \u{b7} log: y");
    }

    /// Catches: a start that runs before each question has its answer, or that sends an answer under another id.
    #[test]
    fn each_need_is_asked_once_and_answered_under_its_id() {
        let told = serde_json::json!([
            {"input": {"id": "port", "description": "", "options": ["1", "2"], "password": false}},
            "pickProcess",
        ]);
        let mut ask = Ask {
            needs: needs(&told),
            ..Ask::default()
        };
        assert_eq!(ask.needs.len(), 2);
        assert_eq!(
            choices(&ask)
                .into_iter()
                .map(|r| r.path)
                .collect::<Vec<_>>(),
            ["1", "2"]
        );
        assert!(!ask.answer("2".into()));
        assert!(ask.answer("42".into()));
        assert_eq!(
            ask.answers,
            [
                ("port".into(), "2".into()),
                ("pickProcess".into(), "42".into())
            ]
        );
        assert_eq!(needs(&serde_json::json!("trust")), [Need::Trust]);
    }

    /// Catches: a stop that does not show its frame, or a variable that does not open.
    #[test]
    fn a_stop_shows_variables_and_frames_and_a_variable_opens() {
        let mut data = stopped();
        assert!(names(&data).iter().any(|n| n == "main"));
        assert!(!names(&data).iter().any(|n| n == "inner"));
        data.open.insert(5);
        data.children.insert(5, vec![child("inner", None)]);
        assert!(names(&data).iter().any(|n| n == "inner"));
    }

    /// Catches: a variable that holds itself opens without an end.
    #[test]
    fn a_variable_that_holds_itself_ends() {
        let mut data = stopped();
        data.open.insert(5);
        data.children.insert(5, vec![child("self", Some(5))]);
        let deep = plan(&data).iter().filter(|r| r.kind == "var").count();
        assert_eq!(deep, DEPTH as usize);
    }
}
