//! The rows of the Run and Debug view, from what the hub answered. No state and no drawing: the same data gives the
//! same rows, and the work is one pass over the data.

use runstav::methods::debug::{DebugChild, DebugConfig, DebugSession};
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash, Hasher};

/// The console lines the view holds; the hub has the older ones.
pub const CONSOLE_LINES: usize = 200;
/// How deep a variable opens: an adapter can give a child that holds itself.
const DEPTH: u32 = 12;

tafl::model! {
    /// One row of the view. KIND: `section`, `config`, `frame`, `scope`, `var`, `watch`, `bp`, `line`, `none`.
    pub struct Row {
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
    }
}

/// A breakpoint of a file.
#[derive(Clone, Debug, PartialEq)]
pub struct Point {
    pub id: u64,
    pub line: u32,
    pub enabled: bool,
}

/// What the rows are made of.
#[derive(Default)]
pub struct Data {
    pub configs: Vec<DebugConfig>,
    pub sessions: Vec<DebugSession>,
    pub watches: Vec<String>,
    /// Each watch's value at this stop.
    pub watched: BTreeMap<String, String>,
    /// The variables that are open, by their reference, and the children read so far.
    pub open: BTreeSet<i64>,
    pub children: BTreeMap<i64, Vec<DebugChild>>,
    pub breakpoints: BTreeMap<String, Vec<Point>>,
    pub console: Vec<String>,
    pub folded: BTreeSet<String>,
}

impl Data {
    /// The session the view shows: the first stopped one, else the first.
    pub fn session(&self) -> Option<&DebugSession> {
        let stopped = self.sessions.iter().find(|s| s.stop.is_some());
        stopped.or_else(|| self.sessions.first())
    }

    pub fn say(&mut self, line: String) {
        self.console.push(line);
        let over = self.console.len().saturating_sub(CONSOLE_LINES);
        self.console.drain(..over);
    }
}

fn row(kind: &str, key: impl Hash, name: &str) -> Row {
    let mut hash = DefaultHasher::new();
    kind.hash(&mut hash);
    key.hash(&mut hash);
    Row {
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
    }
}

/// A section's head; true when its rows follow.
fn section(data: &Data, out: &mut Vec<Row>, key: &str, title: &str) -> bool {
    let mut r = row("section", key, title);
    r.path = key.to_owned();
    r.open = !data.folded.contains(key);
    let open = r.open;
    out.push(r);
    open
}

fn variables(data: &Data, out: &mut Vec<Row>, under: u64, list: &[DebugChild], depth: u32) {
    for child in list {
        let mut r = row("var", (under, &child.name), &child.name);
        r.value = child.value.clone();
        r.depth = depth;
        r.num = child.reference.unwrap_or(0);
        r.more = r.num > 0 && depth < DEPTH;
        r.open = r.more && data.open.contains(&r.num);
        let (id, open, num) = (r.id, r.open, r.num);
        out.push(r);
        if open && let Some(inner) = data.children.get(&num) {
            variables(data, out, id, inner, depth + 1);
        }
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, n)| n)
}

pub fn plan(data: &Data) -> Vec<Row> {
    let mut out = Vec::new();
    let session = data.session();
    if session.is_none() && section(data, &mut out, "configs", "Configurations") {
        for c in &data.configs {
            let mut r = row("config", &c.id, &c.name);
            r.path = c.id.clone();
            r.value = c.ty.clone();
            out.push(r);
        }
        if data.configs.is_empty() {
            out.push(row("none", "configs", "No configuration for this project."));
        }
    }
    if let Some(stop) = session.and_then(|s| s.stop.as_ref())
        && section(data, &mut out, "variables", "Variables")
    {
        for scope in &stop.scopes {
            let mut r = row("scope", &scope.name, &scope.name);
            r.num = scope.reference;
            r.more = true;
            // an expensive scope opens when the user asks for it, the others are closed by the user
            r.open = if scope.expensive {
                data.open.contains(&scope.reference)
            } else {
                !data.folded.contains(&scope.name)
            };
            r.path = scope.name.clone();
            let (id, open) = (r.id, r.open);
            out.push(r);
            if open {
                let list = if scope.expensive {
                    data.children.get(&scope.reference)
                } else {
                    Some(&scope.variables)
                };
                variables(data, &mut out, id, list.map_or(&[][..], Vec::as_slice), 1);
            }
        }
    }
    if section(data, &mut out, "watch", "Watch") {
        for (i, expr) in data.watches.iter().enumerate() {
            let mut r = row("watch", (i, expr), expr);
            r.num = i64::try_from(i).unwrap_or(0);
            r.value = data.watched.get(expr).cloned().unwrap_or_default();
            out.push(r);
        }
    }
    if let Some(stop) = session.and_then(|s| s.stop.as_ref())
        && section(data, &mut out, "stack", "Call Stack")
    {
        for f in &stop.frames {
            let mut r = row("frame", f.id, &f.name);
            r.num = f.id;
            r.path = f.path.clone().unwrap_or_default();
            r.line = f.line;
            r.value = format!("{}:{}", file_name(&r.path), f.line);
            r.current = f.id == stop.frame;
            out.push(r);
        }
    }
    if section(data, &mut out, "breakpoints", "Breakpoints") {
        for (path, points) in &data.breakpoints {
            for p in points {
                let mut r = row("bp", p.id, file_name(path));
                r.num = i64::try_from(p.id).unwrap_or(0);
                r.path = path.clone();
                r.line = p.line;
                r.value = format!("line {}", p.line);
                r.current = p.enabled;
                out.push(r);
            }
        }
    }
    if !data.console.is_empty() && section(data, &mut out, "console", "Console") {
        for (i, line) in data.console.iter().enumerate() {
            out.push(row("line", i, line));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use runstav::methods::debug::{DebugScope, DebugStackFrame, DebugStop};

    fn child(name: &str, reference: Option<i64>) -> DebugChild {
        DebugChild {
            name: name.to_owned(),
            value: "1".to_owned(),
            ty: None,
            reference,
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

    /// Catches: the console keeps every line a program printed.
    #[test]
    fn the_console_keeps_its_last_lines() {
        let mut data = Data::default();
        for i in 0..100_000 {
            data.say(i.to_string());
        }
        assert_eq!(data.console.len(), CONSOLE_LINES);
        assert_eq!(data.console.last().map(String::as_str), Some("99999"));
    }
}
