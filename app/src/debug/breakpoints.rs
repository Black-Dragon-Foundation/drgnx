//! What the user does with breakpoints besides setting one (docs/guide/debugging.md, "Set a breakpoint"): turn one or
//! all off and on, remove all, and type the condition, the hit count or the log message of one from its line.

use std::path::{Path, PathBuf};

use runstav::methods::debug::DebugDataBreakpoints;
use runstav::path_text;
use serde_json::json;

use super::rows::{self, DebugRow, Point};
use super::{DEADLINE, DOC, DebugMsg, why};
use crate::frame::{App, Changed};
use crate::link::Msg;

/// The id of a breakpoint that is typed and not set yet.
const NEW: i64 = -1;
/// The id in the fields that are of a function breakpoint: it has a condition and nothing else.
pub(super) const FUNCTION: i64 = -2;
/// The id in the fields that are of an exception filter: it has a condition and nothing else.
pub(super) const FILTER: i64 = -3;

impl App {
    /// The command ID of this part; none: it is another's.
    pub(super) fn breakpoint_command(
        &mut self,
        os: u64,
        root: &Path,
        id: &str,
    ) -> Option<villa::Result<()>> {
        match id {
            "debug.breakpoint-enable"
            | "debug.breakpoint-condition"
            | "debug.breakpoint-hit-count"
            | "debug.breakpoint-log" => Some(self.debug_caret(os).and_then(|(path, line)| {
                let path = path_text::decode(&path);
                self.breakpoint_at(os, Path::new(&path), line, id)
            })),
            "debug.breakpoints-toggle-all" | "debug.breakpoints-remove-all" => {
                let op = id.trim_start_matches("debug.breakpoints-");
                self.debug_breakpoint(root, json!({ "op": op }));
                // the answer names no file: the lists are read again, after it on the same connection
                self.debug_state(root);
                Some(Ok(()))
            }
            "debug.bp-save" => (self.set_new_breakpoint(root)
                || self.set_function_condition(root)
                || self.set_exception_condition(root))
            .then_some(Ok(())),
            _ => None,
        }
    }

    /// The command ID on the breakpoint at LINE of FILE, from the column's menu or the caret.
    pub(crate) fn breakpoint_at(
        &mut self,
        os: u64,
        file: &Path,
        line: u32,
        id: &str,
    ) -> villa::Result<()> {
        let none = || villa::Error::invalid("No project is open: there is nothing to debug.");
        let root = self.debug_root_of(file, Some(os)).ok_or_else(none)?;
        let path = path_text::encode(file);
        let point = self.debugger.get(&root).and_then(|d| {
            let list = d.data.breakpoints.get(&path)?;
            list.iter().find(|p| p.line == line).cloned()
        });
        let field = match id {
            "debug.run-to-cursor" => return self.run_to_line(os, &root, &path, line),
            "debug.breakpoint-enable" => {
                let point = point
                    .ok_or_else(|| villa::Error::invalid("There is no breakpoint on this line."))?;
                self.turn_breakpoint(&root, point.id, !point.enabled);
                return Ok(());
            }
            "debug.breakpoint-hit-count" => "debug-hit",
            "debug.breakpoint-log" => "debug-log",
            _ => "debug-condition",
        };
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        self.type_breakpoint(os, &root, (&path, &name, line), point, field)
    }

    fn run_to_line(&mut self, os: u64, root: &Path, path: &str, line: u32) -> villa::Result<()> {
        let session = self.debug_session(os)?;
        let params = json!({ "session": session, "path": path, "line": line });
        ask!(
            self,
            root.to_path_buf(),
            serde_json::Value,
            "debug/run-to-cursor",
            params,
            DEADLINE,
            DebugMsg::Done
        );
        Ok(())
    }

    fn turn_breakpoint(&mut self, root: &Path, id: u64, enabled: bool) {
        self.debug_breakpoint(root, json!({ "op": "edit", "id": id, "enabled": enabled }));
    }

    /// Stop when the variable of ROW changes (a data breakpoint: the session's, not kept).
    pub(super) fn debug_watch_change(&mut self, os: u64, row: DebugRow) -> villa::Result<Changed> {
        let session = self.debug_session(os)?;
        let Some(root) = self.debug_root(os) else {
            return Ok(Changed::Nothing);
        };
        // the variable is one of the nearest row above it that is less deep: its scope or its parent
        let rows = self.debugger.get_mut(&root).map(super::Debugger::rows);
        let rows = rows.unwrap_or_default();
        let held = rows
            .iter()
            .position(|r| r.id == row.id)
            .and_then(|at| rows[..at].iter().rev().find(|r| r.depth < row.depth));
        let Some(container) = held.map(|r| r.num).filter(|n| *n > 0) else {
            return Err(villa::Error::invalid(
                "This variable has no container to watch it in.",
            ));
        };
        let params = json!({
            "session": session, "op": "add", "reference": container, "name": row.name,
        });
        self.ask_data(root, params);
        Ok(Changed::Nothing)
    }

    /// The data breakpoint of ROW goes.
    pub(super) fn debug_drop_data(&mut self, os: u64, row: DebugRow) -> villa::Result<Changed> {
        let session = self.debug_session(os)?;
        if let Some(root) = self.debug_root(os) {
            let params = json!({ "session": session, "op": "remove", "data_id": row.path });
            self.ask_data(root, params);
        }
        Ok(Changed::Nothing)
    }

    fn ask_data(&mut self, root: PathBuf, params: serde_json::Value) {
        ask!(
            self,
            root,
            DebugDataBreakpoints,
            "debug/data-breakpoint",
            params,
            DEADLINE,
            DebugMsg::Data
        );
    }

    /// The dot of a breakpoint's row was pressed.
    pub(super) fn debug_enable_row(&mut self, os: u64, row: DebugRow) -> villa::Result<Changed> {
        if let (Some(root), Ok(id)) = (self.debug_root(os), u64::try_from(row.num)) {
            self.turn_breakpoint(&root, id, !row.current);
        }
        Ok(Changed::Nothing)
    }

    /// Run and Debug shows with the fields of the breakpoint at PLACE, and the field FIELD has the keys. POINT: the
    /// breakpoint that is there; none: one is set when the fields are taken.
    fn type_breakpoint(
        &mut self,
        os: u64,
        root: &Path,
        (path, name, line): (&str, &str, u32),
        point: Option<Point>,
        field: &str,
    ) -> villa::Result<()> {
        let after = point.as_ref().and_then(|p| p.after);
        let choices = point
            .as_ref()
            .map(|p| self.waits_choices(root, p.id))
            .unwrap_or_default();
        let Some(d) = self.debugger.get_mut(root) else {
            return Ok(());
        };
        (d.after, d.after_choices) = (after, choices);
        let id = point
            .as_ref()
            .and_then(|p| i64::try_from(p.id).ok())
            .unwrap_or(NEW);
        d.new_at = (id == NEW).then(|| (path.to_owned(), line));
        d.editing = Some((id, format!("{name}, line {line}")));
        let (condition, hit, log) = point
            .map(|p| (p.condition, p.hit, p.log))
            .unwrap_or_default();
        let (held_condition, held_hit, held_log) = (d.condition, d.hit, d.log);
        self.engine.write(tafl::Origin::Model, |w| {
            held_condition.set(w, condition);
            held_hit.set(w, hit);
            held_log.set(w, log);
        });
        self.sync_debugger(root);
        self.go_to_view(os, DOC, true)?;
        self.docs.documents().focus_field(os, field);
        Ok(())
    }

    /// The condition of the function breakpoint of ROW is typed.
    pub(super) fn debug_edit_function(&mut self, os: u64, row: DebugRow) -> villa::Result<Changed> {
        let Some(root) = self.debug_root(os) else {
            return Ok(Changed::Nothing);
        };
        let Some(d) = self.debugger.get_mut(&root) else {
            return Ok(Changed::Nothing);
        };
        d.new_at = Some((row.name.clone(), 0));
        d.editing = Some((FUNCTION, format!("Function {}", row.name)));
        Ok(self.type_condition(os, &root, row.value))
    }

    /// The condition of the exception filter of ROW is typed.
    pub(super) fn debug_edit_filter(&mut self, os: u64, row: DebugRow) -> villa::Result<Changed> {
        let Some(root) = self.debug_root(os) else {
            return Ok(Changed::Nothing);
        };
        let Some(d) = self.debugger.get_mut(&root) else {
            return Ok(Changed::Nothing);
        };
        let at = usize::try_from(row.num).ok();
        let Some(f) = at.and_then(|i| d.data.filters.get(i)) else {
            return Ok(Changed::Nothing);
        };
        d.new_at = Some((format!("{}\n{}", f.adapter, f.filter), 0));
        d.editing = Some((FILTER, format!("Exception: {}", f.label)));
        Ok(self.type_condition(os, &root, row.value))
    }

    /// The condition field of ROOT's view holds NOW and has the keys.
    fn type_condition(&mut self, os: u64, root: &Path, now: String) -> Changed {
        let Some(field) = self.debugger.get(root).map(|d| d.condition) else {
            return Changed::Nothing;
        };
        self.engine
            .write(tafl::Origin::Model, |w| field.set(w, now));
        self.sync_debugger(root);
        self.docs.documents().focus_field(os, "debug-condition");
        self.all_dirty()
    }

    /// The fields are of an exception filter: it gets the typed condition. False: they are not.
    fn set_exception_condition(&mut self, root: &Path) -> bool {
        let Some(d) = self.debugger.get_mut(root) else {
            return false;
        };
        if !matches!(d.editing, Some((FILTER, _))) {
            return false;
        }
        d.editing = None;
        let Some((key, _)) = d.new_at.take() else {
            return true;
        };
        let Some((adapter, name)) = key.split_once('\n') else {
            return true;
        };
        let condition = d.condition;
        let condition = self.engine.peek(condition);
        let op =
            json!({ "op": "filter", "adapter": adapter, "name": name, "condition": condition });
        self.debug_breakpoint(root, op);
        self.debug_state(root);
        true
    }

    /// The fields are of a function breakpoint: it gets the typed condition. False: they are not.
    fn set_function_condition(&mut self, root: &Path) -> bool {
        let Some(d) = self.debugger.get_mut(root) else {
            return false;
        };
        if !matches!(d.editing, Some((FUNCTION, _))) {
            return false;
        }
        d.editing = None;
        let Some((name, _)) = d.new_at.take() else {
            return true;
        };
        let condition = d.condition;
        let condition = self.engine.peek(condition);
        // the hub puts this one in the place of the one of the same name
        let op = json!({ "op": "add-function", "name": name, "condition": condition });
        self.debug_breakpoint(root, op);
        self.debug_state(root);
        true
    }

    /// The fields are of a breakpoint that is not set yet: it is set with what they have. False: they are of one that
    /// is there.
    fn set_new_breakpoint(&mut self, root: &Path) -> bool {
        let Some(d) = self.debugger.get_mut(root) else {
            return false;
        };
        if !matches!(d.editing, Some((NEW, _))) {
            return false;
        }
        d.editing = None;
        let Some((path, line)) = d.new_at.take() else {
            return true;
        };
        let (condition, hit, log) = (d.condition, d.hit, d.log);
        let (condition, hit, log) = (
            self.engine.peek(condition),
            self.engine.peek(hit),
            self.engine.peek(log),
        );
        if condition.is_empty() && hit.is_empty() && log.is_empty() {
            return true;
        }
        let op = json!({
            "op": "add", "path": path, "line": line,
            "condition": condition, "hit": hit, "log": log,
        });
        self.debug_breakpoint(root, op);
        true
    }
}
