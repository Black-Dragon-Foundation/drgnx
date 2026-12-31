//! What the debugger puts in the gutter of each open file (docs/develop/debugging.md, "Marks in the gutter"). It is made
//! from what the view holds, each turn, so no mark of an earlier time stays.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use mynd::{MarkDot, MarkStop, Marks};
use runstav::path_text;
use serde_json::Value;
use skra::DocId;

use super::rows::{Data, Point};
use crate::frame::App;

/// What the last list of a file's breakpoints said of each: the ids that no program has taken.
pub(super) fn note_bound(unbound: &mut HashSet<u64>, list: &Value) {
    for point in list.as_array().into_iter().flatten() {
        let Some(id) = point["id"].as_u64() else {
            continue;
        };
        if point["verified"] == false {
            unbound.insert(id);
        } else {
            unbound.remove(&id);
        }
    }
}

fn dot(point: &Point, unbound: bool) -> MarkDot {
    if !point.enabled {
        MarkDot::Disabled
    } else if unbound {
        MarkDot::Unbound
    } else if !point.log.is_empty() {
        MarkDot::Log
    } else if !point.condition.is_empty() || !point.hit.is_empty() {
        MarkDot::Condition
    } else {
        MarkDot::Bound
    }
}

/// The marks of FILES for the project in ROOT. A file of the project has the column while the project has a breakpoint
/// or a session; a file elsewhere has it only where a program stands in it.
fn marks_of<'a>(
    data: &Data,
    root: &Path,
    unbound: &HashSet<u64>,
    files: impl Iterator<Item = (&'a Path, DocId)>,
) -> HashMap<DocId, Marks> {
    let session = data.session();
    let mut all = HashMap::new();
    if session.is_none() && data.breakpoints.is_empty() {
        return all;
    }
    let stop = session.and_then(|s| s.stop.as_ref());
    let top = stop.and_then(|s| s.frames.first());
    let chosen = stop.and_then(|s| s.frames.iter().find(|f| f.id == s.frame));
    for (path, doc) in files {
        let name = path_text::encode(path);
        let mut marks = Marks::default();
        for point in data.breakpoints.get(&name).into_iter().flatten() {
            // with no session nothing is bound, and nothing says that a breakpoint fails
            let unbound = session.is_some() && unbound.contains(&point.id);
            let line = point.line as usize;
            marks.dots.insert(line, dot(point, unbound));
        }
        if let Some(top) = top.filter(|f| f.path.as_ref() == Some(&name)) {
            let how = if stop.is_some_and(|s| s.reason == "exception") {
                MarkStop::Exception
            } else {
                MarkStop::Here
            };
            marks.stops.insert(top.line as usize, how);
        }
        if let Some(chosen) = chosen.filter(|f| f.path.as_ref() == Some(&name)) {
            marks
                .stops
                .entry(chosen.line as usize)
                .or_insert(MarkStop::Frame);
        }
        if path.starts_with(root) || !marks.stops.is_empty() {
            all.insert(doc, marks);
        }
    }
    all
}

impl App {
    /// Each turn: the gutters show what the debugger holds now. Whether something changed on the screen.
    pub(crate) fn sync_marks(&mut self) -> bool {
        let marks = match &self.debugger {
            Some(d) => marks_of(&d.data, &d.root, &d.unbound, self.file_texts()),
            None => HashMap::new(),
        };
        self.docs.documents().set_marks(marks)
    }

    /// A press on the column of marks at LINE of FILE: its breakpoint goes, or one comes.
    pub(crate) fn toggle_breakpoint(&mut self, file: &Path, line: u32) {
        let path = path_text::encode(file);
        let held = self.debugger.as_ref().and_then(|d| {
            let list = d.data.breakpoints.get(&path)?;
            list.iter().find(|p| p.line == line).map(|p| p.id)
        });
        self.debug_breakpoint(match held {
            Some(id) => serde_json::json!({ "op": "remove", "id": id }),
            None => serde_json::json!({ "op": "add", "path": path, "line": line }),
        });
    }
}

#[cfg(test)]
mod tests {
    use runstav::methods::debug::{DebugSession, DebugStackFrame, DebugStop};

    use super::*;

    fn point(id: u64, line: u32) -> Point {
        Point {
            id,
            line,
            enabled: true,
            condition: String::new(),
            log: String::new(),
            hit: String::new(),
        }
    }

    fn frame(id: i64, line: u32) -> DebugStackFrame {
        DebugStackFrame {
            id,
            path: Some("/p/a.py".to_owned()),
            line,
            ..DebugStackFrame::default()
        }
    }

    #[test]
    fn the_gutter_has_the_breakpoints_and_the_stops_of_a_file() {
        let root = Path::new("/p");
        let (a, b, out) = (
            Path::new("/p/a.py"),
            Path::new("/p/b.py"),
            Path::new("/lib/c.py"),
        );
        let files = [(a, DocId(1)), (b, DocId(2)), (out, DocId(3))];
        let mut data = Data::default();
        let none = HashSet::new();
        // nothing to say: no file has the column
        assert!(marks_of(&data, root, &none, files.into_iter()).is_empty());
        let mut off = point(2, 4);
        off.enabled = false;
        data.breakpoints
            .insert("/p/a.py".to_owned(), vec![point(1, 3), off]);
        let unbound = HashSet::from([1]);
        let all = marks_of(&data, root, &unbound, files.into_iter());
        // with no session, a breakpoint is not "unbound"; each file of the project has the column
        assert_eq!(all[&DocId(1)].dots[&3], MarkDot::Bound);
        assert_eq!(all[&DocId(1)].dots[&4], MarkDot::Disabled);
        assert!(all[&DocId(2)].dots.is_empty());
        assert!(!all.contains_key(&DocId(3)));
        data.sessions = vec![DebugSession {
            id: "s".to_owned(),
            state: "stopped".to_owned(),
            stop: Some(DebugStop {
                reason: "breakpoint".to_owned(),
                frames: vec![frame(10, 3), frame(11, 9)],
                frame: 11,
                ..DebugStop::default()
            }),
            ..DebugSession::default()
        }];
        let all = marks_of(&data, root, &unbound, files.into_iter());
        assert_eq!(all[&DocId(1)].dots[&3], MarkDot::Unbound);
        assert_eq!(all[&DocId(1)].stops[&3], MarkStop::Here);
        assert_eq!(all[&DocId(1)].stops[&9], MarkStop::Frame);
    }
}
