//! The page of a debug session's memory, machine code, object graph or past stop (docs/guide/debugging.md): one tab
//! of lines, read from the hub. One page holds what was asked last; an answer for another place is dropped.

use std::collections::{BTreeMap, HashMap};

use kvardi::Lp;
use mot::Token as T;
use mynd::Pad;
use mynd::kit::{Tone, size};
use runstav::methods::debug::{
    DebugDisassembly, DebugMemory, DebugSourceText, DisassembledInstruction,
};
use runstav::methods::debug_heap::DebugHeapGraph;
use runstav::methods::debug_runs::DebugPastStop;
use serde_json::{Value, json};
use smidja::{How, OpenOpts, Ref};
use tafl::{List, Obj, Origin};

use super::{DEADLINE, DebugMsg, why};
use crate::frame::App;
use crate::link::Msg;

pub(crate) const PAGE: &str = "debug-code";

/// The bytes of one screen of the memory page, and the instructions of one of the other.
const BYTES: i64 = 256;
const INSTRUCTIONS: i64 = 64;
const ROW_BYTES: usize = 16;

tafl::model! {
    #[derive(Default)]
    pub struct Head {
        pub title: String,
        pub error: String,
        /// The page shows machine code, and its program is stopped.
        pub machine: bool,
        pub stopped: bool,
        /// What the page says of its step keys.
        pub chip: String,
    }
}

tafl::model! {
    #[derive(Default)]
    pub struct MachineLine {
        pub id: u64,
        pub text: String,
        /// An instruction's address and bytes; empty on every other line.
        pub address: String,
        pub bytes: String,
        /// 0: no column; 1: no breakpoint; 2: one that the program stops at; 3: one that it does not.
        pub dot: u32,
        /// The program stands here.
        pub here: bool,
        /// A function's name or the source place over instructions.
        pub head: bool,
    }
}

/// What a page shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    Memory,
    Instructions,
    /// The objects that the expression REFERENCE reaches; empty: that the frame's locals reach.
    Graph,
    /// Stop OFFSET of the recorded run SESSION.
    Past,
    /// The source REFERENCE of the session: a frame whose code is no file.
    Source,
}

/// What the page reads: SESSION's REFERENCE from OFFSET (bytes of memory, else instructions).
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub what: What,
    pub session: String,
    pub reference: String,
    /// The variable's or the frame's name.
    pub of: String,
    pub offset: i64,
}

#[derive(Clone, Copy)]
struct Core {
    head: Obj<Head>,
    lines: List<MachineLine>,
    /// The same lines with no bytes, for a narrow tab.
    narrow: List<MachineLine>,
}

/// The tabs that show the page, and what it shows.
#[derive(Default)]
pub(crate) struct Pages {
    open: BTreeMap<u64, u64>,
    core: Option<Core>,
    shown: Vec<(u64, Obj<MachineLine>)>,
    narrow_shown: Vec<(u64, Obj<MachineLine>)>,
    place: Option<Place>,
    lines: Vec<String>,
    code: Vec<DisassembledInstruction>,
    /// The instruction the program stands at.
    here: Option<String>,
    error: String,
}

impl Pages {
    /// The session of the page, when it shows WHAT.
    pub(super) fn session(&self, what: What) -> Option<String> {
        let place = self.place.as_ref().filter(|p| p.what == what)?;
        Some(place.session.clone())
    }

    /// The address of the line that ARG is.
    pub(super) fn address_of(&self, arg: tafl::AnyObj) -> Option<String> {
        let mut all = self.shown.iter().chain(&self.narrow_shown);
        let at = usize::try_from(all.find(|(_, o)| o.erase() == arg)?.0).ok()?;
        let code = lines_of(&self.code);
        code.get(&at).cloned()
    }

    /// The program stands at HERE now (none: it runs). True when it moved; a stop at an instruction that the page
    /// does not have makes the page one of that place, to be read.
    pub(super) fn follow(&mut self, here: Option<String>) -> (bool, bool) {
        if self.here == here {
            return (false, false);
        }
        self.here.clone_from(&here);
        let away = here
            .filter(|h| !self.code.is_empty() && !lines_of(&self.code).values().any(|a| a == h));
        let Some(at) = away else {
            return (true, false);
        };
        let Some(place) = self.place.as_mut() else {
            return (true, false);
        };
        place.reference = at;
        place.offset = 0;
        (true, true)
    }
}

/// The address of each instruction line of CODE, by its place among the lines.
fn lines_of(code: &[DisassembledInstruction]) -> HashMap<usize, String> {
    super::machine::lines(code, None, None, |_, _| None)
        .into_iter()
        .enumerate()
        .filter(|(_, l)| !l.address.is_empty())
        .map(|(i, l)| (i, l.address))
        .collect()
}

/// The bytes of base64 DATA; a character of another alphabet ends them.
fn bytes(data: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 4 * 3);
    let (mut bits, mut held) = (0u32, 0u32);
    for c in data.bytes() {
        let six = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => break,
        };
        bits = (bits << 6) | u32::from(six);
        held += 6;
        if held >= 8 {
            held -= 8;
            out.push((bits >> held) as u8);
        }
    }
    out
}

/// A screen of memory: each line its address, its bytes in hex, and what they are as text.
fn memory_lines(got: &DebugMemory) -> Vec<String> {
    let start = u64::from_str_radix(got.address.trim_start_matches("0x"), 16).unwrap_or(0);
    let mut out: Vec<String> = bytes(&got.data)
        .chunks(ROW_BYTES)
        .enumerate()
        .map(|(i, row)| {
            let hex: Vec<String> = row.iter().map(|b| format!("{b:02x}")).collect();
            let text: String = row
                .iter()
                .map(|&b| match b {
                    0x20..=0x7e => char::from(b),
                    _ => '.',
                })
                .collect();
            let at = start.wrapping_add((i * ROW_BYTES) as u64);
            format!("{at:#018x}  {:<47}  {text}", hex.join(" "))
        })
        .collect();
    if let Some(n) = got.unreadable.filter(|n| *n > 0) {
        out.push(format!("{n} bytes after these cannot be read."));
    }
    if out.is_empty() {
        out.push("Nothing can be read here.".to_owned());
    }
    out
}

/// The object graph: each object with its path and type, then its fields; a mark stands at a new or changed one.
fn graph_lines(got: &DebugHeapGraph) -> Vec<String> {
    let mut out = Vec::new();
    for n in &got.nodes {
        let mark = if got.added.contains(&n.id) {
            "+ "
        } else if got.changed.contains(&n.id) {
            "* "
        } else {
            ""
        };
        out.push(format!("{mark}{} : {}", n.path, n.ty));
        for f in &n.fields {
            let to =
                f.to.as_ref()
                    .and_then(|to| got.nodes.iter().find(|x| x.id == *to));
            let mut line = format!("    {} = {}", f.name, f.value);
            if let Some(to) = to {
                line.push_str(&format!("  \u{2192} {}", to.path));
            }
            if let Some(cut) = f.cut {
                line.push_str(&format!("  (+{cut} not shown)"));
            }
            out.push(line);
        }
    }
    if out.is_empty() {
        out.push("It holds no object.".to_owned());
    }
    out
}

/// A recorded stop: its frames, then each scope with its variables, as they were fetched then.
fn past_lines(got: &DebugPastStop) -> Vec<String> {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let mut out = vec!["Call stack".to_owned()];
    for f in list(&got.capture["frames"]) {
        out.push(format!("    {}  :{}", text(&f["name"]), f["line"]));
    }
    for scope in list(&got.capture["scopes"]) {
        out.push(text(&scope["scope"]["name"]));
        for v in list(&scope["variables"]) {
            out.push(format!("    {} = {}", text(&v["name"]), text(&v["value"])));
        }
    }
    if got.capture["cut"].as_u64().is_some_and(|n| n > 0) {
        out.push(format!("{} values were not kept.", got.capture["cut"]));
    }
    out
}

impl mynd::Present for MachineLine {
    fn present(ui: &mut mynd::Ui, line: Obj<Self>) {
        ui.switch(
            move |r| {
                let x = line.get(r);
                (x.dot, x.here, !x.address.is_empty())
            },
            move |ui, (dot, here, instruction)| {
                let (dot, here, instruction) = (*dot, *here, *instruction);
                if !instruction {
                    ui.text(move |r| line.get(r).text)
                        .style(mynd::Style::Code)
                        .colour(T::Muted)
                        .cut();
                    return;
                }
                let mut b = ui.row(move |ui| {
                    if dot > 0 {
                        ui.row(move |ui| {
                            if dot > 1 {
                                ui.text(move |_| match dot {
                                    2 => "\u{25cf}".to_owned(),
                                    _ => "\u{25cb}".to_owned(),
                                })
                                .style(mynd::Style::Code)
                                .colour(T::Error);
                            }
                        })
                        .width(Lp(size::TREE_ROW))
                        .label("Breakpoint at this instruction")
                        .press("debug.asm-dot", Some(line.erase()));
                    }
                    ui.row(move |ui| {
                        if here {
                            ui.icon(|_| mynd::Icon("chevron-right"))
                                .width(Lp(size::CHEVRON))
                                .colour(T::Warn);
                        }
                    })
                    .width(Lp(size::CHEVRON));
                    ui.text(move |r| line.get(r).address)
                        .style(mynd::Style::Code)
                        .colour(T::Subtle);
                    ui.text(move |r| line.get(r).bytes)
                        .style(mynd::Style::Code)
                        .colour(T::Muted);
                    ui.text(move |r| line.get(r).text)
                        .style(mynd::Style::Code)
                        .cut();
                });
                b.gap(Lp(size::S2))
                    .centre()
                    .press("debug.asm-line", Some(line.erase()));
                if here {
                    b.fill(T::WarnTint);
                }
            },
        );
    }

    fn commands(c: &mut mynd::Commands<Self>) {
        c.default("debug.asm-line").add("debug.asm-dot");
    }
}

/// A tab narrower than this has no bytes, no chip and no "read again", logical px.
const NARROW: f32 = 600.0;

fn page(ui: &mut mynd::Ui, core: Core, wide: bool) {
    let h = core.head;
    let lines = if wide { core.lines } else { core.narrow };
    ui.column(move |ui| {
        ui.pane_head(move |ui| {
            ui.text(move |r| h.get(r).title).style(mynd::Style::Strong);
            ui.spacer();
            ui.when(
                move |r| h.get(r).machine && h.get(r).stopped,
                |ui| {
                    ui.icon_button(
                        mynd::Icon("redo-dot"),
                        "Step over one instruction",
                        "debug.asm-step-over",
                    );
                    ui.icon_button(
                        mynd::Icon("arrow-down-to-dot"),
                        "Step into one instruction",
                        "debug.asm-step-in",
                    );
                    ui.icon_button(
                        mynd::Icon("arrow-up-from-dot"),
                        "Step out one instruction",
                        "debug.asm-step-out",
                    );
                },
            );
            if wide {
                ui.text(move |r| h.get(r).chip)
                    .style(mynd::Style::Small)
                    .colour(T::Subtle);
            }
            ui.icon_button(mynd::Icon("chevron-up"), "Earlier", "debug.code-earlier");
            ui.icon_button(mynd::Icon("chevron-down"), "Later", "debug.code-later");
            if wide {
                ui.icon_button(mynd::Icon("refresh-cw"), "Read again", "debug.code-again");
            }
        });
        ui.when(
            move |r| !h.get(r).error.is_empty(),
            move |ui| {
                ui.column(move |ui| {
                    ui.notice("circle-alert", Tone::Error, move |r| h.get(r).error);
                })
                .pad(Pad::xy(size::S3, size::S1));
            },
        );
        ui.column(move |ui| {
            ui.list(lines, |ui, line| {
                ui.show(line);
            })
            .group(PAGE)
            .label("Memory or machine code")
            .height(mynd::Size::Fill(1.0));
        })
        .height(mynd::Size::Fill(1.0))
        .pad(Pad::xy(size::S3, size::S2));
    })
    .gap(Lp(size::S1))
    .fill(T::Editor)
    .width(mynd::Size::Fill(1.0))
    .height(mynd::Size::Fill(1.0));
}

fn install(docs: &mut mynd::Documents, name: &str, core: Core) {
    docs.present::<MachineLine>();
    docs.register(name, move |ui, _| {
        ui.room(&[NARROW], &[], move |ui, now| {
            ui.switch(
                move |r| now.get(r).0 > 0,
                move |ui, wide| page(ui, core, *wide),
            );
        })
        .width(mynd::Size::Fill(1.0))
        .height(mynd::Size::Fill(1.0));
        Ok(())
    });
}

impl App {
    /// The page shows PLACE, in a tab of window OS.
    pub(crate) fn open_code(&mut self, os: u64, place: Place) -> villa::Result<()> {
        let machine = (place.what == What::Instructions).then(|| place.session.clone());
        self.debug_code.place = Some(place);
        self.debug_code.lines.clear();
        self.debug_code.code.clear();
        self.debug_code.error.clear();
        let page = Ref::Page {
            page_kind: PAGE.to_owned(),
            key: None,
        };
        self.intent(os, |d, w| {
            let opts = OpenOpts::default();
            d.open(w, page, How::Pin, opts, smidja::Origin::User)
                .map(|_| ())
        })
        .map_err(|r| villa::Error::refused(r.to_string()))?;
        let tab = self.current_tab(os);
        self.keys_to(os, tab);
        if let Some(session) = machine {
            self.debug_code.here = None;
            self.ask_instructions(&session);
            let root = self.debug_root_of_session_id(&session);
            if let Some(root) = root {
                self.machine_follows(&root);
            }
        }
        self.read_code();
        self.draw_code();
        Ok(())
    }

    /// The page with the text of frame ID that is no file, with LINES as the adapter's answer (a scene has no hub).
    pub(crate) fn debug_source_shown(
        &mut self,
        os: u64,
        root: &std::path::Path,
        id: i64,
        lines: Vec<String>,
    ) -> villa::Result<()> {
        self.debug_source_of(os, root, id)?;
        if let Some(place) = self.debug_code.place.clone() {
            self.code_told(&place, &Ok(lines));
        }
        Ok(())
    }

    /// Tab TAB of window OS has the page, in the document NAME.
    pub(crate) fn bind_code(&mut self, tab: u64, os: u64, name: &str) {
        if self.debug_code.open.insert(tab, os).is_some() {
            return;
        }
        let core = match self.debug_code.core {
            Some(core) => core,
            None => {
                let e = &mut self.engine;
                let core = Core {
                    lines: e.list::<MachineLine>(),
                    narrow: e.list::<MachineLine>(),
                    head: e.write(Origin::Model, |w| w.insert(Head::default())),
                };
                self.debug_code.core = Some(core);
                core
            }
        };
        install(self.docs.documents(), name, core);
        self.draw_code();
    }

    pub(crate) fn unbind_code(&mut self, tab: u64) {
        self.debug_code.open.remove(&tab);
    }

    pub(crate) fn code_tabs(&self) -> Vec<u64> {
        self.debug_code.open.keys().copied().collect()
    }

    /// The documents were made again: each page is installed in the new ones.
    pub(crate) fn code_again(&mut self, name: impl Fn(u64) -> String) {
        let Some(core) = self.debug_code.core else {
            return;
        };
        for tab in self.code_tabs() {
            install(self.docs.documents(), &name(tab), core);
        }
    }

    /// The page is a screen earlier (BY -1) or later (BY 1), or read again (BY 0).
    pub(crate) fn move_code(&mut self, by: i64) {
        let Some(place) = self.debug_code.place.as_mut() else {
            return;
        };
        let step = match place.what {
            What::Memory => BYTES,
            What::Instructions => INSTRUCTIONS,
            // a graph and a past stop have one screen
            What::Graph | What::Past | What::Source => 0,
        };
        place.offset = place.offset.saturating_add(by.saturating_mul(step));
        self.debug_code.error.clear();
        self.read_code();
        self.draw_code();
    }

    pub(super) fn read_code(&mut self) {
        let Some(place) = self.debug_code.place.clone() else {
            return;
        };
        let mut params: Value = json!({
            "session": place.session,
            "reference": place.reference,
        });
        match place.what {
            What::Memory => {
                params["offset"] = json!(place.offset);
                params["count"] = json!(BYTES);
                ask!(
                    self,
                    std::path::PathBuf::new(),
                    DebugMemory,
                    "debug/read-memory",
                    params,
                    DEADLINE,
                    move |got: Result<DebugMemory, _>| DebugMsg::Code {
                        place,
                        got: got.map(|m| memory_lines(&m)),
                    }
                );
            }
            What::Instructions => {
                params["instruction_offset"] = json!(place.offset);
                params["count"] = json!(INSTRUCTIONS);
                ask!(
                    self,
                    std::path::PathBuf::new(),
                    DebugDisassembly,
                    "debug/disassemble",
                    params,
                    DEADLINE,
                    move |got: Result<DebugDisassembly, _>| DebugMsg::Machine {
                        place,
                        got: got.map(super::machine::told),
                    }
                );
            }
            What::Graph => {
                let params = if place.reference.is_empty() {
                    json!({ "session": place.session, "locals": true })
                } else {
                    json!({ "session": place.session, "expr": place.reference })
                };
                ask!(
                    self,
                    std::path::PathBuf::new(),
                    DebugHeapGraph,
                    "debug/heap",
                    params,
                    DEADLINE,
                    move |got: Result<DebugHeapGraph, _>| DebugMsg::Code {
                        place,
                        got: got.map(|g| graph_lines(&g)),
                    }
                );
            }
            What::Source => {
                let number = place.reference.parse::<i64>().unwrap_or(0);
                let params = json!({ "session": place.session, "ref": number });
                ask!(
                    self,
                    std::path::PathBuf::new(),
                    DebugSourceText,
                    "debug/source",
                    params,
                    DEADLINE,
                    move |got: Result<DebugSourceText, _>| DebugMsg::Code {
                        place,
                        got: got.map(|s| s.text.lines().map(str::to_owned).collect()),
                    }
                );
            }
            What::Past => {
                let params = json!({ "run": place.session, "stop": place.offset });
                ask!(
                    self,
                    std::path::PathBuf::new(),
                    DebugPastStop,
                    "debug/run/stop",
                    params,
                    DEADLINE,
                    move |got: Result<DebugPastStop, _>| DebugMsg::Code {
                        place,
                        got: got.map(|s| past_lines(&s)),
                    }
                );
            }
        }
    }

    /// The answer for PLACE. True when the page changed.
    pub(crate) fn code_told(
        &mut self,
        place: &Place,
        got: &Result<Vec<String>, super::Why>,
    ) -> bool {
        if self.debug_code.place.as_ref() != Some(place) {
            return false;
        }
        match got {
            Ok(lines) => self.debug_code.lines.clone_from(lines),
            Err(e) => self.debug_code.error.clone_from(&e.1),
        }
        self.draw_code();
        true
    }

    /// The instructions for PLACE. True when the page changed.
    pub(crate) fn machine_told(
        &mut self,
        place: &Place,
        got: &Result<Vec<DisassembledInstruction>, super::Why>,
    ) -> bool {
        if self.debug_code.place.as_ref() != Some(place) {
            return false;
        }
        match got {
            Ok(code) => self.debug_code.code.clone_from(code),
            Err(e) => self.debug_code.error.clone_from(&e.1),
        }
        self.draw_code();
        true
    }

    /// The lines of the page now: the instructions with their marks, else the text that came.
    fn asm_page_lines(&mut self) -> Vec<MachineLine> {
        let Some(session) = self.debug_code.session(What::Instructions) else {
            let lines = self.debug_code.lines.iter().enumerate();
            return lines
                .map(|(i, text)| MachineLine {
                    id: i as u64,
                    text: text.clone(),
                    ..MachineLine::default()
                })
                .collect();
        };
        let code = self.debug_code.code.clone();
        if code.is_empty() {
            return Vec::new();
        }
        let mut words = HashMap::new();
        for i in &code {
            if let (Some(path), Some(line)) = (&i.path, i.line)
                && !words.contains_key(&(path.clone(), line))
            {
                let found = self.source_line(path, line);
                words.insert((path.clone(), line), found);
            }
        }
        let points = self.debugger.values().map(|d| &d.data.instructions);
        let points = points.into_iter().find(|i| i.session == session);
        let here = self.debug_code.here.as_deref();
        super::machine::lines(&code, points, here, |path, line| {
            words.get(&(path.to_owned(), line)).cloned().flatten()
        })
    }

    pub(super) fn draw_code(&mut self) {
        let Some(core) = self.debug_code.core else {
            return;
        };
        let session = self.debug_code.session(What::Instructions);
        let stopped = session.as_deref().is_some_and(|id| {
            let mut all = self.debugger.values().flat_map(|d| &d.data.sessions);
            all.any(|s| s.id == id && s.stop.is_some())
        });
        let cannot = session.as_deref().is_some_and(|id| {
            let mut all = self.debugger.values().map(|d| &d.data.instructions);
            all.any(|i| i.session == id && i.cannot)
        });
        let want = self.asm_page_lines();
        let pages = &mut self.debug_code;
        let head = Head {
            title: pages.place.as_ref().map_or_else(
                || "Open it again from Run and Debug.".to_owned(),
                |p| {
                    let what = match p.what {
                        What::Memory => "Memory",
                        What::Instructions => "Machine code",
                        What::Graph => "Objects",
                        What::Past => "Recorded stop",
                        What::Source => "Source",
                    };
                    format!("{what} of {}", p.of)
                },
            ),
            error: pages.error.clone(),
            machine: session.is_some(),
            stopped,
            chip: match (&session, cannot) {
                (None, _) => String::new(),
                (Some(_), true) => "This debugger cannot stop at an instruction".to_owned(),
                (Some(_), false) => "The step keys go one instruction here".to_owned(),
            },
        };
        let narrow: Vec<MachineLine> = want
            .iter()
            .map(|l| MachineLine {
                bytes: String::new(),
                ..l.clone()
            })
            .collect();
        let lists = [
            (want, core.lines, &mut pages.shown),
            (narrow, core.narrow, &mut pages.narrow_shown),
        ];
        self.engine.write(Origin::Model, |w| {
            core.head.update(w, |m| *m = head);
            for (want, list, shown) in lists {
                let held: HashMap<u64, Obj<MachineLine>> = shown.iter().copied().collect();
                let objs: Vec<(u64, Obj<MachineLine>)> = want
                    .into_iter()
                    .map(|line| match held.get(&line.id) {
                        Some(o) => {
                            let id = line.id;
                            o.update(w, |m| *m = line);
                            (id, *o)
                        }
                        None => (line.id, w.insert(line)),
                    })
                    .collect();
                crate::models::order(w, list, shown, &objs);
                *shown = objs;
            }
        });
        self.all_dirty();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Catches: a memory page with bytes at the wrong address or a byte lost between the base64 groups.
    #[test]
    fn memory_is_shown_with_its_addresses() {
        // 17 bytes: "Hello, debugger!" and a zero
        let got = DebugMemory {
            address: "0x1000".into(),
            data: "SGVsbG8sIGRlYnVnZ2VyIQA=".into(),
            unreadable: Some(3),
        };
        let lines = memory_lines(&got);
        assert_eq!(
            lines[0],
            "0x0000000000001000  48 65 6c 6c 6f 2c 20 64 65 62 75 67 67 65 72 21  Hello, debugger!"
        );
        assert!(lines[1].starts_with("0x0000000000001010  00 "));
        assert_eq!(lines[2], "3 bytes after these cannot be read.");
    }
}
