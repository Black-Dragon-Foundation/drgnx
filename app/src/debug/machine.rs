//! Machine code on the page of lines (docs/guide/debugging.md, "Machine code"): one line for each instruction with
//! the column of instruction breakpoints and the arrow of the stop. The breakpoints are the session's: the hub holds
//! them, `rows::Data` has what it said last.

use std::path::PathBuf;

use runstav::methods::debug::{DebugBreakpointsView, DebugDisassembly, DisassembledInstruction};
use runstav::path_text;
use serde_json::{Value, json};

use super::code::{MachineLine, What};
use super::rows::Data;
use super::{DEADLINE, DebugMsg, why};
use crate::frame::{App, Changed};
use crate::link::Msg;

/// An instruction breakpoint of a session.
#[derive(Clone, Debug, PartialEq)]
pub struct Instr {
    pub n: u64,
    pub address: String,
    pub verified: bool,
    pub enabled: bool,
}

/// The instruction breakpoints of a session, as the hub's view `{session, breakpoints}` has them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Instrs {
    pub session: String,
    pub points: Vec<Instr>,
    /// The adapter cannot stop at an instruction.
    pub cannot: bool,
}

impl Instrs {
    /// The list of SESSION from the view's BREAKPOINTS.
    pub(super) fn take(&mut self, session: &str, breakpoints: &[Value]) {
        if self.session != session {
            session.clone_into(&mut self.session);
            self.cannot = false;
        }
        self.points = breakpoints
            .iter()
            .filter_map(|b| {
                Some(Instr {
                    n: b["n"].as_u64()?,
                    address: b["instruction"].as_str()?.to_owned(),
                    verified: b["verified"] == true,
                    enabled: b["enabled"] != false,
                })
            })
            .collect();
    }
}

/// The same address, whatever zeros the adapter wrote before it.
fn same(a: &str, b: &str) -> bool {
    let number = |a: &str| u64::from_str_radix(a.trim_start_matches("0x"), 16).ok();
    a == b || (number(a).is_some() && number(a) == number(b))
}

/// The lines of CODE: a function's name where it begins, the source place above each change of it (with the words of
/// the line when SOURCE has them), then each instruction with its mark, and HERE where the program stands.
pub(super) fn lines(
    code: &[DisassembledInstruction],
    points: Option<&Instrs>,
    here: Option<&str>,
    source: impl Fn(&str, u32) -> Option<String>,
) -> Vec<MachineLine> {
    let mut out = Vec::new();
    let (mut symbol, mut place) = (None, None);
    let head = |text: String| MachineLine {
        text,
        head: true,
        ..MachineLine::default()
    };
    let column = !points.is_some_and(|p| p.cannot);
    for i in code {
        if i.symbol.is_some() && i.symbol != symbol {
            symbol.clone_from(&i.symbol);
            out.push(head(format!(
                "{}:",
                i.symbol.as_deref().unwrap_or_default()
            )));
        }
        if let (Some(path), Some(line)) = (&i.path, i.line)
            && place != Some((path.clone(), line))
        {
            place = Some((path.clone(), line));
            let name = super::rows::file_name(path);
            let words = source(path, line).unwrap_or_default();
            out.push(head(
                format!("{name}:{line}  {words}").trim_end().to_owned(),
            ));
        }
        let found = points
            .into_iter()
            .flat_map(|p| &p.points)
            .find(|p| same(&p.address, &i.address));
        let dot = match found {
            _ if !column => 0,
            None => 1,
            Some(p) if p.verified && p.enabled => 2,
            Some(_) => 3,
        };
        out.push(MachineLine {
            address: i.address.clone(),
            bytes: i.bytes.clone().unwrap_or_default(),
            text: i.instruction.clone(),
            dot,
            here: here.is_some_and(|h| same(h, &i.address)),
            ..MachineLine::default()
        });
    }
    if out.is_empty() {
        out.push(head("The adapter gave no instructions here.".to_owned()));
    }
    for (i, line) in out.iter_mut().enumerate() {
        line.id = i as u64;
    }
    out
}

impl App {
    /// The list of the instruction breakpoints of the session that the page reads.
    pub(super) fn ask_instructions(&mut self, session: &str) {
        let Some(root) = self.debug_root_of_session_id(session) else {
            return;
        };
        let params = json!({
            "root": path_text::encode(&root),
            "session": session,
            "kind": "instruction",
        });
        ask!(
            self,
            root,
            DebugBreakpointsView,
            "debug/breakpoints",
            params,
            DEADLINE,
            DebugMsg::Instructions
        );
    }

    /// A change of SESSION's instruction breakpoints: OP.
    pub(super) fn instruction_op(&mut self, session: &str, op: Value) {
        let Some(root) = self.debug_root_of_session_id(session) else {
            return;
        };
        let params = json!({
            "root": path_text::encode(&root),
            "session": session,
            "kind": "instruction",
            "op": op,
        });
        ask!(
            self,
            root,
            DebugBreakpointsView,
            "debug/breakpoints",
            params,
            DEADLINE,
            DebugMsg::Instructions
        );
    }

    /// A breakpoint at the instruction ADDRESS of the page's session comes, or goes.
    pub(super) fn toggle_instruction(&mut self, address: &str) {
        let Some(session) = self.debug_code.session(What::Instructions) else {
            return;
        };
        let held = self
            .debugger
            .values()
            .map(|d| &d.data.instructions)
            .find(|i| i.session == session);
        if held.is_some_and(|i| i.cannot) {
            return;
        }
        let at = held.and_then(|i| i.points.iter().find(|p| same(&p.address, address)));
        let op = match at {
            Some(p) => json!({ "op": "remove-instruction", "id": p.n }),
            None => json!({ "op": "add-instruction", "instruction": address }),
        };
        self.instruction_op(&session, op);
    }

    /// A key that means something else while the machine code page has the keys: F9 sets an instruction breakpoint
    /// and a step goes one instruction. None: the page does not have the keys.
    pub(super) fn machine_key(&mut self, os: u64, id: &str) -> Option<villa::Result<Changed>> {
        let step = match id {
            "debug.toggle-breakpoint" => None,
            "debug.step-over" => Some("next"),
            "debug.step-in" => Some("step-in"),
            "debug.step-out" => Some("step-out"),
            _ => return None,
        };
        let (command, arg) = self.docs.docs().focus_press(os)?;
        if !command.0.starts_with("debug.asm-") {
            return None;
        }
        let address = self.debug_code.address_of(arg?)?;
        match step {
            None => self.toggle_instruction(&address),
            Some(op) => self.instruction_step(op),
        }
        Some(Ok(self.all_dirty()))
    }

    /// One instruction OP (`next`, `step-in`, `step-out`) of the session of the page.
    pub(super) fn instruction_step(&mut self, op: &str) {
        let Some(session) = self.debug_code.session(What::Instructions) else {
            return;
        };
        let Some(root) = self.debug_root_of_session_id(&session) else {
            return;
        };
        let params = json!({ "session": session, "op": op, "granularity": "instruction" });
        ask!(
            self,
            root,
            Value,
            "debug/control",
            params,
            DEADLINE,
            DebugMsg::Done
        );
    }

    /// The answer of the hub with the instruction breakpoints of the project at ROOT.
    pub(super) fn instructions_told(
        &mut self,
        root: &std::path::Path,
        got: &Result<DebugBreakpointsView, super::Why>,
    ) {
        let Some(d) = self.debugger.get_mut(root) else {
            return;
        };
        match got {
            Ok(view) => {
                let session = view.session.as_deref().unwrap_or_default();
                d.data.instructions.take(session, &view.breakpoints);
                if let Some(supported) = view.supported {
                    d.data.instructions.cannot = !supported;
                }
            }
            Err(e) => d.error.clone_from(&e.1),
        }
        self.sync_debugger(root);
        self.draw_code();
    }

    /// The state of the project at ROOT came: the arrow of the page goes where its session stands. A stop at an
    /// instruction that the page does not have reads the page again.
    pub(super) fn machine_follows(&mut self, root: &std::path::Path) {
        let Some(session) = self.debug_code.session(What::Instructions) else {
            return;
        };
        let Some(d) = self.debugger.get(root) else {
            return;
        };
        let Some(s) = d.data.sessions.iter().find(|s| s.id == session) else {
            return;
        };
        let here = s.stop.as_ref().and_then(|stop| {
            let frame = stop.frames.iter().find(|f| f.id == stop.frame)?;
            frame.instruction.clone()
        });
        let (moved, away) = self.debug_code.follow(here);
        if away {
            self.read_code();
        }
        if moved {
            self.draw_code();
        }
    }

    /// The words of line LINE of the file PATH, when a tab shows its text.
    pub(super) fn source_line(&mut self, path: &str, line: u32) -> Option<String> {
        let file = PathBuf::from(path_text::decode(path));
        let encoded = path_text::encode(&file);
        self.code_of_line(&encoded, line)
    }
}

/// The lines that `debug/disassemble` answered with.
pub(super) fn told(d: DebugDisassembly) -> Vec<DisassembledInstruction> {
    d.instructions
}

/// What `rows::Data` holds of the instruction breakpoints for the session that shows.
pub(super) fn shown(data: &Data) -> &[Instr] {
    let session = data.session().map(|s| s.id.as_str());
    if session == Some(data.instructions.session.as_str()) {
        &data.instructions.points
    } else {
        &[]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(address: &str, line: u32) -> DisassembledInstruction {
        DisassembledInstruction {
            address: address.to_owned(),
            bytes: Some("90".to_owned()),
            instruction: "nop".to_owned(),
            symbol: Some("pack_size".to_owned()),
            path: Some("/p/a.rs".to_owned()),
            line: Some(line),
            end_line: None,
        }
    }

    // Catches: a source line above every instruction, a breakpoint at an address written with other zeros, or a
    // column for an adapter that cannot stop there
    #[test]
    fn the_lines_have_the_source_once_and_the_marks_of_their_addresses() {
        let code = [at("0x0010", 3), at("0x0011", 3), at("0x0012", 4)];
        let mut points = Instrs::default();
        points.take(
            "s1",
            &[json!({"n": 1, "instruction": "0x11", "verified": true})],
        );
        let got = lines(&code, Some(&points), Some("0x12"), |_, _| None);
        let seen: Vec<(&str, u32, bool)> = got
            .iter()
            .map(|l| (l.text.as_str(), l.dot, l.here))
            .collect();
        assert_eq!(
            seen,
            [
                ("pack_size:", 0, false),
                ("a.rs:3", 0, false),
                ("nop", 1, false),
                ("nop", 2, false),
                ("a.rs:4", 0, false),
                ("nop", 1, true),
            ]
        );
        points.cannot = true;
        let got = lines(&code, Some(&points), None, |_, _| None);
        assert!(got.iter().all(|l| l.dot == 0));
    }
}
