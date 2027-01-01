//! What the debugger puts in the gutter of each open file (docs/develop/debugging.md, "Marks in the gutter"). It is made
//! from what the view holds, each turn, so no mark of an earlier time stays.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use mynd::view::ViewModel;
use mynd::{MarkDot, MarkStop, Marks};
use runstav::path_text;
use serde_json::Value;
use skra::DocId;
use tafl::Obj;
use vefr::Anchor;

use super::follow;
use super::rows::{Data, Point};
use crate::frame::App;

/// What the last list of a file's breakpoints said of each: the ids that no program has taken, and in words (SAID) why,
/// or the line where the adapter put one that it could not put where it was asked.
pub(super) fn note_bound(
    unbound: &mut HashSet<u64>,
    said: &mut BTreeMap<u64, String>,
    list: &Value,
) {
    for point in list.as_array().into_iter().flatten() {
        let Some(id) = point["id"].as_u64() else {
            continue;
        };
        let at = point["bound_line"]
            .as_u64()
            .filter(|at| Some(*at) != point["line"].as_u64());
        let waits = point["waiting"] == true;
        let why = if point["verified"] == false && !waits {
            unbound.insert(id);
            Some(
                point["message"]
                    .as_str()
                    .unwrap_or("not bound yet")
                    .to_owned(),
            )
        } else {
            unbound.remove(&id);
            at.map(|at| format!("bound at line {at}"))
        };
        match why {
            Some(why) => said.insert(id, why),
            None => said.remove(&id),
        };
    }
}

pub(super) fn dot(point: &Point, unbound: bool) -> MarkDot {
    if !point.enabled {
        MarkDot::Disabled
    } else if point.waiting && point.after.is_some() {
        // it was not sent to the program yet: that is not a failure to bind
        MarkDot::Waiting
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

/// The breakpoints and the stops of FILES. Which file has the column with none of them is [`App::sync_marks`]'s rule.
fn marks_of<'a>(
    data: &Data,
    unbound: &HashSet<u64>,
    files: impl Iterator<Item = (&'a Path, DocId)>,
) -> HashMap<DocId, Marks> {
    let session = data.session();
    let mut all = HashMap::new();
    let stop = session.and_then(|s| s.stop.as_ref());
    let top = stop.and_then(|s| s.frames.first());
    let chosen = stop.and_then(|s| s.frames.iter().find(|f| f.id == s.frame));
    for (path, doc) in files {
        let name = path_text::encode(path);
        let mut marks = Marks::default();
        // a probe's ring; a breakpoint of the same line is drawn over it
        for probe in data
            .probes
            .list
            .iter()
            .filter(|p| p.enabled && p.path == name)
        {
            marks.dots.insert(probe.line as usize, MarkDot::Probe);
        }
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
        if !marks.dots.is_empty() || !marks.stops.is_empty() {
            all.insert(doc, marks);
        }
    }
    all
}

impl App {
    /// The breakpoints of each open text go to the lines that they stand at now, and the hub gets those of a text that
    /// its file has. Whether a line changed.
    fn follow_breakpoints(&mut self) -> bool {
        let texts: Vec<(String, DocId)> = self
            .file_texts()
            .map(|(path, doc)| (path_text::encode(path), doc))
            .collect();
        let docs = self.docs.docs();
        let (mut moves, mut changed) = (Vec::new(), Vec::new());
        for (root, d) in &mut self.debugger {
            let (points, followed) = (&mut d.data.breakpoints, &mut d.followed);
            let lines = |points: &[Point]| points.iter().map(|p| p.line).collect::<Vec<_>>();
            let mut differs = false;
            followed.retain(|path, file| {
                let open = texts.iter().any(|(p, doc)| p == path && *doc == file.doc);
                if let Some(list) = points.get_mut(path).filter(|_| !open) {
                    let before = lines(list);
                    file.release(list);
                    differs |= before != lines(list);
                }
                open
            });
            for (path, doc) in &texts {
                let Some(list) = points.get_mut(path) else {
                    continue;
                };
                let file = followed
                    .entry(path.clone())
                    .or_insert_with(|| follow::File::new(*doc, false));
                let before = lines(list);
                let told = docs.text_doc(*doc, |t| {
                    let above = u32::try_from(t.begins().line).unwrap_or(0);
                    let saved = !crate::unsaved::is_unsaved(t.state());
                    file.follow(t.buffer(), saved, above, list)
                });
                moves.extend(
                    told.into_iter()
                        .flatten()
                        .map(|(id, line)| (root.clone(), id, line)),
                );
                differs |= before != lines(list);
            }
            if differs {
                changed.push(root.clone());
            }
        }
        for (root, id, line) in moves {
            let op = serde_json::json!({ "op": "move", "id": id, "line": line });
            self.debug_breakpoint(&root, op);
        }
        for root in &changed {
            self.sync_debugger(root);
        }
        !changed.is_empty()
    }

    /// Each turn: the gutters show what the debugger holds now. Whether something changed on the screen.
    pub(crate) fn sync_marks(&mut self) -> bool {
        let moved = self.follow_breakpoints();
        let mut marks: HashMap<DocId, Marks> = HashMap::new();
        // a file that takes a breakpoint has the column, with or without one, so that no text moves when one comes
        for (path, doc) in self.file_texts() {
            if self.debugger_of(path, None).is_some() {
                marks.entry(doc).or_default();
            }
        }
        for d in self.debugger.values() {
            for (doc, of) in marks_of(&d.data, &d.unbound, self.file_texts()) {
                let held = marks.entry(doc).or_default();
                held.dots.extend(of.dots);
                held.stops.extend(of.stops);
            }
        }
        let dots = self.sync_dots();
        self.docs.documents().set_marks(marks) || moved || dots
    }

    /// The file and the line (from 1) at AT of view VIEW, and whether a breakpoint stands there; none where no debugger
    /// takes a breakpoint: no project is open, the view has no file, or no shipped adapter knows the file's language.
    pub(crate) fn line_breakpoint(
        &mut self,
        view: Obj<ViewModel>,
        at: &Anchor,
    ) -> Option<(PathBuf, u32, bool)> {
        let tab = self.tab_of_view(view)?;
        let path = self.path_of_tab(tab)?;
        let root = self.debugger_of(&path, self.window_of_view(view))?;
        let docs = self.docs.docs();
        let doc = docs.view_doc(view).ok()?;
        let line = docs.text_doc(doc, |d| {
            let line = d.buffer().line_of_char(d.buffer().resolve(at).ok()?);
            Some(d.begins().line + line + 1)
        });
        let line = u32::try_from(line.ok()??).ok()?;
        let d = self.debugger.get(&root)?;
        let held = d.data.breakpoints.get(&path_text::encode(&path));
        let held = held.is_some_and(|list| list.iter().any(|p| p.line == line));
        Some((path, line, held))
    }

    /// The project whose debugger takes a breakpoint in FILE, as window OS shows it: a shipped adapter knows the
    /// file's language.
    fn debugger_of(&self, file: &Path, os: Option<u64>) -> Option<PathBuf> {
        let languages = self.languages();
        let language = languages.language_of(file)?;
        let mut adapters = languages.manifests().iter().flat_map(|m| &m.adapters);
        adapters
            .any(|a| a.languages.iter().any(|l| l == language))
            .then_some(())?;
        self.debug_root_of(file, os)
    }

    /// Whether the breakpoint on LINE of FILE is on; none: no breakpoint is there.
    pub(crate) fn breakpoint_is_on(&self, file: &Path, line: u32) -> Option<bool> {
        let root = self.debug_root_of(file, None)?;
        let list = self
            .debugger
            .get(&root)?
            .data
            .breakpoints
            .get(&path_text::encode(file))?;
        list.iter().find(|p| p.line == line).map(|p| p.enabled)
    }

    /// A press on the column of marks at LINE of FILE in window OS: its breakpoint goes, or one comes.
    pub(crate) fn toggle_breakpoint(&mut self, os: Option<u64>, file: &Path, line: u32) {
        let Some(root) = self.debug_root_of(file, os) else {
            return;
        };
        let path = path_text::encode(file);
        let held = self.debugger.get(&root).and_then(|d| {
            let list = d.data.breakpoints.get(&path)?;
            list.iter().find(|p| p.line == line).map(|p| p.id)
        });
        if held.is_none() {
            let doc = self
                .file_texts()
                .find(|(p, _)| *p == file)
                .map(|(_, doc)| doc);
            if let (Some(doc), Some(d)) = (doc, self.debugger.get_mut(&root)) {
                // the one that comes is set on the text as it is now
                d.followed
                    .entry(path.clone())
                    .or_insert_with(|| follow::File::new(doc, true));
            }
        }
        let op = match held {
            Some(id) => serde_json::json!({ "op": "remove", "id": id }),
            None => serde_json::json!({ "op": "add", "path": path, "line": line }),
        };
        self.debug_breakpoint(&root, op);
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
            column: None,
            enabled: true,
            condition: String::new(),
            log: String::new(),
            hit: String::new(),
            after: None,
            waiting: false,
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
        let (a, b, out) = (
            Path::new("/p/a.py"),
            Path::new("/p/b.py"),
            Path::new("/lib/c.py"),
        );
        let files = [(a, DocId(1)), (b, DocId(2)), (out, DocId(3))];
        let mut data = Data::default();
        let none = HashSet::new();
        // nothing to say: no file has a mark
        assert!(marks_of(&data, &none, files.into_iter()).is_empty());
        let mut off = point(2, 4);
        off.enabled = false;
        data.breakpoints
            .insert("/p/a.py".to_owned(), vec![point(1, 3), off]);
        let unbound = HashSet::from([1]);
        let all = marks_of(&data, &unbound, files.into_iter());
        // with no session, a breakpoint is not "unbound"
        assert_eq!(all[&DocId(1)].dots[&3], MarkDot::Bound);
        assert_eq!(all[&DocId(1)].dots[&4], MarkDot::Disabled);
        assert!(!all.contains_key(&DocId(2)));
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
        let all = marks_of(&data, &unbound, files.into_iter());
        assert_eq!(all[&DocId(1)].dots[&3], MarkDot::Unbound);
        assert_eq!(all[&DocId(1)].stops[&3], MarkStop::Here);
        assert_eq!(all[&DocId(1)].stops[&9], MarkStop::Frame);
    }
}
