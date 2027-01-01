//! Breakpoints at a part of a line (docs/guide/debugging.md, "A part of a line"): a dot stands in the text before the
//! character. While a program is stopped, a line with a breakpoint shows a ring at each other place that the adapter
//! can stop at. A dot is no part of the text.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use kvardi::Lp;
use mynd::MarkDot;
use mynd::view::ViewModel;
use runstav::methods::debug::DebugBreakpointLocationsList;
use runstav::path_text;
use serde_json::json;
use skra::DocId;
use tafl::Obj;

use super::{DEADLINE, DebugMsg, why};
use crate::frame::{App, Changed};
use crate::link::Msg;

/// The columns (from 1) and the dots of one line, from the columns PLACES that the adapter can stop at and the
/// breakpoints of the line: (column, dot) of each that has a column; LINE_DOT: the line has its own dot.
fn of_line(places: &[u32], points: &[(u32, MarkDot)], line_dot: bool) -> Vec<(u32, MarkDot)> {
    let mut out = points.to_vec();
    // rings only where there are two places or more, and none at the place that the line's own dot stands for
    if places.len() >= 2 {
        for (i, column) in places.iter().enumerate() {
            let taken = points.iter().any(|(c, _)| c == column);
            if !taken && !(i == 0 && line_dot) {
                out.push((*column, MarkDot::Pale));
            }
        }
    }
    out.sort_by_key(|(column, _)| *column);
    out.dedup_by_key(|(column, _)| *column);
    out
}

/// The word of LINE at column COLUMN (from 1).
fn word(line: &str, column: u32) -> String {
    let from = line.chars().skip(column.saturating_sub(1) as usize);
    from.take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect()
}

impl App {
    /// The dots of each open text, and the places of each stopped line that has a breakpoint. Whether a view changed.
    pub(crate) fn sync_dots(&mut self) -> bool {
        let texts: Vec<(PathBuf, DocId)> = self
            .file_texts()
            .map(|(path, doc)| (path.to_owned(), doc))
            .collect();
        let mut all: HashMap<DocId, Vec<(usize, MarkDot)>> = HashMap::new();
        let mut asks = Vec::new();
        let mut words = Vec::new();
        let docs = self.docs.docs();
        for (root, d) in &self.debugger {
            let session = d.data.session();
            let stopped = session.filter(|s| s.stop.is_some()).map(|s| s.id.clone());
            for (path, doc) in &texts {
                let name = path_text::encode(path);
                let Some(points) = d.data.breakpoints.get(&name) else {
                    continue;
                };
                let mut lines: Vec<u32> = points.iter().map(|p| p.line).collect();
                lines.sort_unstable();
                lines.dedup();
                let found = docs.text_doc(*doc, |t| {
                    let (buf, first) = (t.buffer(), t.begins().line);
                    let mut dots = Vec::new();
                    for line in &lines {
                        let Some(range) = (*line as usize)
                            .checked_sub(first + 1)
                            .and_then(|at| buf.line_chars(at))
                        else {
                            continue;
                        };
                        let places = d.data.places.get(&(name.clone(), *line));
                        if places.is_none()
                            && let Some(session) = &stopped
                        {
                            asks.push((root.clone(), session.clone(), name.clone(), *line));
                        }
                        let on = points.iter().filter(|p| p.line == *line);
                        let line_dot = on.clone().any(|p| p.column.is_none());
                        let here: Vec<(u32, MarkDot)> = on
                            .filter_map(|p| {
                                let column = p.column?;
                                let unbound = session.is_some() && d.unbound.contains(&p.id);
                                let text = buf.slice(range.clone()).to_string();
                                words.push((root.clone(), p.id, word(&text, column)));
                                Some((column, super::marks::dot(p, unbound)))
                            })
                            .collect();
                        let places = match &stopped {
                            Some(_) => places.map_or(&[][..], Vec::as_slice),
                            None => &[],
                        };
                        for (column, dot) in of_line(places, &here, line_dot) {
                            let at = range.start + column.saturating_sub(1) as usize;
                            if at <= range.end {
                                dots.push((at, dot));
                            }
                        }
                    }
                    dots
                });
                if let Ok(found) = found
                    && !found.is_empty()
                {
                    let held = all.entry(*doc).or_default();
                    held.extend(found);
                    held.sort_by_key(|(at, _)| *at);
                    held.dedup_by_key(|(at, _)| *at);
                }
            }
        }
        let mut told = Vec::new();
        for (root, id, word) in words {
            if let Some(d) = self.debugger.get_mut(&root)
                && d.data.words.get(&id) != Some(&word)
            {
                d.data.words.insert(id, word);
                told.push(root);
            }
        }
        for root in told {
            self.sync_debugger(&root);
        }
        for (root, session, path, line) in asks {
            let Some(d) = self.debugger.get_mut(&root) else {
                continue;
            };
            // asked once for each stop
            d.data.places.insert((path.clone(), line), Vec::new());
            let params = json!({ "session": session, "path": path, "line": line });
            ask!(
                self,
                root,
                DebugBreakpointLocationsList,
                "debug/breakpoint-locations",
                params,
                DEADLINE,
                move |got| DebugMsg::Places { path, line, got }
            );
        }
        self.docs.documents().set_line_dots(&all)
    }

    /// A breakpoint at column COLUMN (from 1) of LINE of FILE, as window OS shows it, comes or goes.
    pub(crate) fn toggle_part(&mut self, os: u64, file: &Path, line: u32, column: u32) {
        let Some(root) = self.debug_root_of(file, Some(os)) else {
            return;
        };
        let path = path_text::encode(file);
        let d = self.debugger.get(&root);
        let held = d.and_then(|d| {
            let list = d.data.breakpoints.get(&path)?;
            let own = d.data.places.get(&(path.clone(), line));
            let first = own.and_then(|p| p.first()) == Some(&column);
            list.iter()
                .filter(|p| p.line == line)
                .find(|p| p.column == Some(column) || (first && p.column.is_none()))
                .map(|p| p.id)
        });
        let op = match held {
            Some(id) => json!({ "op": "remove", "id": id }),
            None => json!({ "op": "add", "path": path, "line": line, "column": column }),
        };
        self.debug_breakpoint(&root, op);
    }

    /// A press at AT of window OS on a dot in a text.
    pub(crate) fn press_dot(&mut self, os: u64, at: (Lp, Lp)) -> Option<Changed> {
        let (view, char) = self.docs.documents().line_dot_at(os, at)?;
        let (file, line, column) = self.place_of_char(view, char)?;
        self.toggle_part(os, &file, line, column);
        Some(self.dirty(os))
    }

    /// The file, the line (from 1) and the column (from 1) of the char CHAR of view VIEW.
    fn place_of_char(&mut self, view: Obj<ViewModel>, char: usize) -> Option<(PathBuf, u32, u32)> {
        let file = self.file_of_view(view)?;
        let docs = self.docs.docs();
        let doc = docs.view_doc(view).ok()?;
        let at = docs.text_doc(doc, |t| {
            let line = t.buffer().line_of_char(char);
            let start = t.buffer().line_chars(line)?.start;
            Some((t.begins().line + line + 1, char.saturating_sub(start) + 1))
        });
        let (line, column) = at.ok()??;
        Some((file, u32::try_from(line).ok()?, u32::try_from(column).ok()?))
    }

    /// The breakpoint at the cursor of window OS comes or goes (with or without a session).
    pub(super) fn toggle_part_at_cursor(&mut self, os: u64) -> villa::Result<()> {
        let none = || villa::Error::invalid("No file is open.");
        let (tab, view) = self.shown_view(os).ok_or_else(none)?;
        let path = self.path_of_tab(tab).ok_or_else(none)?;
        let (line, column) = self.docs.documents().view_cursor(view).ok_or_else(none)?;
        let line = u32::try_from(line + 1).unwrap_or(1);
        let column = u32::try_from(column + 1).unwrap_or(1);
        self.toggle_part(os, &path, line, column);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Catches: a ring where the line's own dot already stands, and rings on a line with one place
    #[test]
    fn rings_stand_at_the_other_places_of_a_line_and_the_breakpoints_keep_theirs() {
        let none: [(u32, MarkDot); 0] = [];
        assert!(of_line(&[5], &none, true).is_empty());
        assert_eq!(
            of_line(&[5, 12, 20], &[(12, MarkDot::Bound)], true),
            [(12, MarkDot::Bound), (20, MarkDot::Pale)]
        );
        assert_eq!(
            of_line(&[5, 12], &none, false),
            [(5, MarkDot::Pale), (12, MarkDot::Pale)]
        );
        assert_eq!(
            of_line(&[], &[(3, MarkDot::Disabled)], false),
            [(3, MarkDot::Disabled)]
        );
        assert_eq!(word("    let units = total(x);", 17), "total");
    }
}
