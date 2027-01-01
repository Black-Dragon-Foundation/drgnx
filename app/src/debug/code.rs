//! The page of a debug session's memory, machine code, object graph or past stop (docs/guide/debugging.md): one tab
//! of lines, read from the hub. One page holds what was asked last; an answer for another place is dropped.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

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
use smidja::{How, OpenOpts, Ref, TabFields};
use tafl::{List, Obj, Origin};

use super::graph::{self, Graph, Item};
use super::{DEADLINE, DebugMsg, why};
use crate::frame::{App, Changed};
use crate::link::Msg;

pub(crate) const PAGE: &str = "debug-code";
/// The tag of the view of the cards.
const CANVAS: &str = "debug-graph";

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
        /// Memory and machine code have an earlier and a later screen.
        pub paged: bool,
        pub stopped: bool,
        /// What the page says of its step keys.
        pub chip: String,
        /// A recorded stop says which it is; a program that is stopped now has the button "Back to live".
        pub banner: String,
        pub live: bool,
        /// The page is an object graph; it draws the cards, else the list.
        pub graph: bool,
        pub cards: bool,
        /// How many objects the graph has, and that some are not drawn.
        pub note: String,
        /// More objects can be drawn.
        pub more: bool,
    }
}

tafl::model! {
    #[derive(Default)]
    pub struct Drawing {
        pub items: Drawn,
    }
}

/// What the view of the cards draws, each piece with what a click on it means. It has no reader by name.
#[derive(Clone, Default, PartialEq)]
pub struct Drawn(Arc<Vec<(Item, Option<Obj<GraphHit>>)>>);

impl tafl::IntoDyn for Drawn {
    fn to_dyn(&self) -> tafl::Dyn {
        tafl::Dyn::Nil
    }
}

tafl::model! {
    /// What a click on a card means: the card, and the field or the title row.
    #[derive(Default)]
    pub struct GraphHit {
        pub card: u32,
        pub field: u32,
    }
}

impl mynd::Present for GraphHit {
    fn present(_: &mut mynd::Ui, _: Obj<Self>) {}

    fn commands(c: &mut mynd::Commands<Self>) {
        c.default("debug.graph-go");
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
    /// The change of an agent that passed its run: the text each file would have.
    Fix,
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
    drawing: Obj<Drawing>,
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
    graph: Graph,
    /// The line of the page where a recorded run stopped, and what the page says of that stop.
    mark: Option<usize>,
    banner: String,
    /// The objects that the next read of a graph asks for; 0: the hub's own number.
    limit: u32,
    /// The size of the view of the cards, and the things a click on one means.
    size: (f32, f32),
    hits: HashMap<(u32, u32), Obj<GraphHit>>,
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
fn banner(place: &Place, got: &DebugPastStop) -> String {
    let changed = got.source["not_what_ran"].as_bool() == Some(true);
    let files = if changed {
        "the file is not as it ran"
    } else {
        "files as they ran"
    };
    format!(
        "{} \u{b7} stop {} \u{b7} {files}",
        place.of, got.stop["index"]
    )
}

/// The lines of a recorded stop and the one where it stopped: the text of the file as it ran, then [`past_lines`].
fn past_page(got: &DebugPastStop) -> (Vec<String>, Option<usize>) {
    let mut out = Vec::new();
    let mut mark = None;
    if let Some(text) = got.source["text"].as_str() {
        let at = got.stop["line"].as_u64().unwrap_or(0);
        for (n, line) in (1_u64..).zip(text.lines()) {
            if n == at {
                mark = Some(out.len());
            }
            out.push(format!("{n:>4}  {line}"));
        }
        out.push(String::new());
    }
    out.extend(past_lines(got));
    (out, mark)
}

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
                    let mut row = ui.row(move |ui| {
                        ui.text(move |r| line.get(r).text)
                            .style(mynd::Style::Code)
                            .colour(if here { T::Fg } else { T::Muted })
                            .cut();
                    });
                    // the line where a recorded run stopped
                    if here {
                        row.fill(T::WarnTint);
                    }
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

/// The cards and their lines.
fn cards(ui: &mut mynd::Ui, drawing: Obj<Drawing>) {
    ui.column(move |ui| {
        ui.canvas("Objects", move |r, pen| {
            for (item, hit) in drawing.get(r).items.0.iter() {
                match item {
                    Item::Box {
                        at,
                        size,
                        token,
                        label,
                        ..
                    } => {
                        let shape = pen.rect(graph::lp(*at), graph::lp(*size)).style(*token);
                        if let Some(hit) = hit {
                            shape.present(*hit).label(label);
                        }
                    }
                    Item::Line { from, to, token } => {
                        pen.line(graph::lp(*from), graph::lp(*to)).style(*token);
                    }
                    Item::Text { at, words, token } => {
                        pen.text(graph::lp(*at), words).style(*token);
                    }
                }
            }
        })
        .width(mynd::Size::Fill(1.0))
        .height(mynd::Size::Fill(1.0))
        .tag(CANVAS);
    })
    .height(mynd::Size::Fill(1.0))
    .pad(Pad::xy(size::S3, size::S2));
}

fn page(ui: &mut mynd::Ui, core: Core, wide: bool) {
    let h = core.head;
    let drawing = core.drawing;
    let lines = if wide { core.lines } else { core.narrow };
    ui.column(move |ui| {
        ui.pane_head(move |ui| {
            ui.text(move |r| h.get(r).title).style(mynd::Style::Strong);
            ui.spacer();
            if wide {
                ui.when(
                    move |r| h.get(r).graph,
                    |ui| {
                        ui.icon_button(mynd::Icon("list"), "List or cards", "debug.graph-list");
                    },
                );
            }
            ui.when(
                move |r| h.get(r).more,
                |ui| {
                    ui.icon_button(mynd::Icon("plus"), "Draw up to 200", "debug.graph-more");
                },
            );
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
            // an arrow that moves nothing is not drawn
            ui.when(
                move |r| h.get(r).paged,
                |ui| {
                    ui.icon_button(mynd::Icon("chevron-up"), "Earlier", "debug.code-earlier");
                    ui.icon_button(mynd::Icon("chevron-down"), "Later", "debug.code-later");
                },
            );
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
        ui.when(
            move |r| !h.get(r).banner.is_empty(),
            move |ui| {
                ui.row(move |ui| {
                    ui.icon(|_| mynd::Icon("history")).colour(T::Muted);
                    ui.text(move |r| h.get(r).banner)
                        .style(mynd::Style::Small)
                        .cut();
                    ui.spacer();
                    ui.when(
                        move |r| h.get(r).live,
                        |ui| {
                            ui.button_any("debug.code-live", None);
                        },
                    );
                })
                .pad(Pad::xy(size::S3, size::S1))
                .fill(T::Panel);
            },
        );
        ui.when(
            move |r| !h.get(r).note.is_empty(),
            move |ui| {
                ui.column(move |ui| {
                    ui.text(move |r| h.get(r).note)
                        .style(mynd::Style::Small)
                        .colour(T::Subtle);
                })
                .pad(Pad::xy(size::S3, 0.0));
            },
        );
        ui.switch(
            move |r| wide && h.get(r).cards,
            move |ui, drawn| {
                if *drawn {
                    cards(ui, drawing);
                } else {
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
                }
            },
        );
    })
    .gap(Lp(size::S1))
    .fill(T::Editor)
    .width(mynd::Size::Fill(1.0))
    .height(mynd::Size::Fill(1.0));
}

fn install(docs: &mut mynd::Documents, name: &str, core: Core) {
    docs.present::<MachineLine>();
    docs.present::<GraphHit>();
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
        // the tab of a text that is no file says whose it is
        let source = (place.what == What::Source).then(|| format!("Source of {}", place.of));
        self.debug_code.place = Some(place);
        self.debug_code.lines.clear();
        self.debug_code.code.clear();
        self.debug_code.error.clear();
        self.debug_code.graph = Graph::default();
        self.debug_code.mark = None;
        self.debug_code.banner.clear();
        self.debug_code.limit = 0;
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
        if let Some(tab) = tab {
            let named = self.intent(os, |d, _| {
                let fields = TabFields {
                    title: Some(source.clone().unwrap_or_else(|| "Debug".to_owned())),
                    ..TabFields::default()
                };
                d.update_tab(tab, fields).map(|_| ())
            });
            if let Err(why) = named {
                tracing::debug!("the tab of the page has no name: {why}");
            }
        }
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
                    drawing: e.write(Origin::Model, |w| w.insert(Drawing::default())),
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
        // the page is closed: the hub forgets the graph
        if self.debug_code.open.is_empty()
            && let Some(got) = self.debug_code.graph.got.take()
        {
            let params = json!({ "graph": got.graph });
            ask!(
                self,
                std::path::PathBuf::new(),
                Value,
                "debug/heap/close",
                params,
                DEADLINE,
                DebugMsg::Done
            );
        }
    }

    /// A read of the object graph for PLACE came. True when the page changed.
    pub(crate) fn graph_told(
        &mut self,
        place: &Place,
        got: &Result<DebugHeapGraph, super::Why>,
    ) -> bool {
        if self.debug_code.place.as_ref() != Some(place) {
            return false;
        }
        match got {
            Ok(got) => {
                self.debug_code.lines = graph_lines(got);
                self.debug_code.graph.take(got.clone());
            }
            Err(e) => self.debug_code.error.clone_from(&e.1),
        }
        self.draw_code();
        true
    }

    /// The hub read the open graph again at a new stop (`debug-heap`).
    pub(super) fn graph_pushed(&mut self, data: &Value) -> bool {
        let Ok(got) = serde_json::from_value::<DebugHeapGraph>(data.clone()) else {
            return false;
        };
        let open = self.debug_code.graph.got.as_ref();
        if open.is_none_or(|g| g.graph != got.graph) {
            return false;
        }
        self.debug_code.lines = graph_lines(&got);
        self.debug_code.graph.take(got);
        self.draw_code();
        true
    }

    /// Whether the page of window OS shows cards and has the keys.
    fn graph_keys(&mut self, os: u64) -> bool {
        let pages = &self.debug_code;
        if pages.graph.list || pages.graph.got.is_none() {
            return false;
        }
        let Some(tab) = self.current_tab(os) else {
            return false;
        };
        if self.debug_code.open.get(&tab.0) != Some(&os) {
            return false;
        }
        let docs = self.docs.docs();
        docs.focused(os).is_none_or(|b| docs.tag(b) == Some(CANVAS))
    }

    /// An arrow key goes to the next card, `Tab` to the next field, `Enter` to the object of the field.
    pub(super) fn graph_key(&mut self, os: u64, ev: lykill::KeyEvent) -> Option<Changed> {
        use lykill::{KeyCode, Named};
        if !self.graph_keys(os) {
            return None;
        }
        let size = self.debug_code.size;
        let g = &mut self.debug_code.graph;
        let toward = match ev.key {
            KeyCode::Named(Named::Left) => Some((-1, 0)),
            KeyCode::Named(Named::Right) => Some((1, 0)),
            KeyCode::Named(Named::Up) => Some((0, -1)),
            KeyCode::Named(Named::Down) => Some((0, 1)),
            KeyCode::Named(Named::Tab) => {
                g.next_field();
                None
            }
            KeyCode::Named(Named::Enter) => {
                let to = g.target(g.card, g.field)?;
                g.choose(to, graph::TITLE, size);
                None
            }
            _ => return None,
        };
        if let Some((dx, dy)) = toward
            && let Some(next) = g.toward(dx, dy)
        {
            g.choose(next, graph::TITLE, size);
        }
        self.draw_code();
        Some(self.all_dirty())
    }

    pub(super) fn graph_command(&mut self, os: u64, id: &str, arg: Option<tafl::AnyObj>) {
        match id {
            "debug.graph-list" => self.debug_code.graph.list ^= true,
            "debug.graph-more" => {
                self.debug_code.limit = graph::MOST;
                self.read_code();
            }
            "debug.graph-go" => {
                let pages = &mut self.debug_code;
                let mut all = pages.hits.iter();
                let Some((&(card, field), _)) = all.find(|(_, o)| Some(o.erase()) == arg) else {
                    return;
                };
                let (card, size) = (card as usize, pages.size);
                match pages.graph.target(card, field) {
                    Some(to) => pages.graph.choose(to, graph::TITLE, size),
                    None => pages.graph.choose(card, field, size),
                }
                // a click gives the page the keys
                let tab = self.current_tab(os);
                self.keys_to(os, tab);
            }
            _ => {}
        }
        self.draw_code();
    }

    /// A scroll over the cards moves them; none: the pointer is elsewhere.
    pub(crate) fn graph_scroll(
        &mut self,
        os: u64,
        at: kvardi::WindowPos,
        s: &skel::event::ScrollEv,
    ) -> Option<Changed> {
        let at = self.lp_at(os, at);
        let over = self.graph_rect(os).filter(|r| r.contains((at.0, at.1)))?;
        let (dx, dy) = if s.v120x != 0 || s.v120y != 0 {
            let step = |v: i32| v as f32 / 120.0 * 60.0;
            (step(s.v120x), step(s.v120y))
        } else {
            (s.dx as f32, s.dy as f32)
        };
        let pages = &mut self.debug_code;
        let got = pages.graph.got.as_ref()?;
        let most = graph::most_offset(got, (over.w.0, over.h.0));
        let (x, y) = pages.graph.offset;
        pages.graph.offset = ((x + dx).clamp(0.0, most.0), (y + dy).clamp(0.0, most.1));
        self.draw_code();
        Some(self.all_dirty())
    }

    fn graph_rect(&mut self, os: u64) -> Option<mynd::LpRect> {
        let docs = self.docs.docs();
        let block = *docs.tagged(os, CANVAS).first()?;
        docs.placed(block).map(|p| p.rect)
    }

    /// Each turn: the cards are drawn for the size of their view. Whether they were drawn again.
    pub(crate) fn sync_graph(&mut self) -> bool {
        if self.debug_code.graph.got.is_none() {
            return false;
        }
        let windows: Vec<u64> = self.debug_code.open.values().copied().collect();
        let size = windows.into_iter().find_map(|os| self.graph_rect(os));
        let Some(size) = size.map(|r| (r.w.0, r.h.0)) else {
            return false;
        };
        if self.debug_code.size == size {
            return false;
        }
        self.debug_code.size = size;
        self.draw_code();
        true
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
            What::Graph | What::Past | What::Source | What::Fix => 0,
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
                let mut params = if place.reference.is_empty() {
                    json!({ "session": place.session, "locals": true })
                } else {
                    json!({ "session": place.session, "expr": place.reference })
                };
                if self.debug_code.limit > 0 {
                    params["limit"] = json!(self.debug_code.limit);
                }
                ask!(
                    self,
                    std::path::PathBuf::new(),
                    DebugHeapGraph,
                    "debug/heap",
                    params,
                    DEADLINE,
                    move |got| DebugMsg::Graph { place, got }
                );
            }
            // its lines come with the event, not from the hub
            What::Fix => {}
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
                    move |got| DebugMsg::Past { place, got }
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

    /// The recorded stop for PLACE: the file as it ran with the stopped line, then the stack and the values. True when
    /// the page changed.
    pub(crate) fn past_told(
        &mut self,
        place: &Place,
        got: &Result<DebugPastStop, super::Why>,
    ) -> bool {
        if self.debug_code.place.as_ref() != Some(place) {
            return false;
        }
        match got {
            Ok(got) => {
                let (lines, mark) = past_page(got);
                self.debug_code.lines = lines;
                self.debug_code.mark = mark;
                self.debug_code.banner = banner(place, got);
            }
            Err(e) => self.debug_code.error.clone_from(&e.1),
        }
        self.draw_code();
        true
    }

    /// The page draws LINES, which are not read from the hub.
    pub(super) fn show_lines(&mut self, lines: Vec<String>) {
        self.debug_code.lines = lines;
        self.draw_code();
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
                    here: self.debug_code.mark == Some(i),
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
        let live = self
            .debugger
            .values()
            .any(|d| d.data.session().is_some_and(|s| s.stop.is_some()));
        let pages = &mut self.debug_code;
        let size = if pages.size == (0.0, 0.0) {
            (1200.0, 800.0)
        } else {
            pages.size
        };
        let graphed = pages.place.as_ref().is_some_and(|p| p.what == What::Graph)
            && pages.graph.got.is_some();
        let items = pages.graph.draw(size);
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
                        What::Fix => "Change",
                    };
                    format!("{what} of {}", p.of)
                },
            ),
            error: pages.error.clone(),
            machine: session.is_some(),
            paged: pages
                .place
                .as_ref()
                .is_some_and(|p| matches!(p.what, What::Memory | What::Instructions)),
            stopped,
            chip: match (&session, cannot) {
                (None, _) => String::new(),
                (Some(_), true) => "This debugger cannot stop at an instruction".to_owned(),
                (Some(_), false) => "The step keys go one instruction here".to_owned(),
            },
            graph: graphed,
            cards: graphed && !pages.graph.list,
            note: if graphed {
                pages.graph.note()
            } else {
                String::new()
            },
            more: graphed && pages.graph.more(),
            banner: pages.banner.clone(),
            live: !pages.banner.is_empty() && live,
        };
        let hits = &mut pages.hits;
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
            let items: Vec<(Item, Option<Obj<GraphHit>>)> = items
                .iter()
                .map(|item| {
                    let hit = match item {
                        Item::Box {
                            hit: Some((card, field)),
                            ..
                        } => {
                            let (card, field) = (*card, *field);
                            let made = || w.insert(GraphHit { card, field });
                            Some(*hits.entry((card, field)).or_insert_with(made))
                        }
                        _ => None,
                    };
                    (item.clone(), hit)
                })
                .collect();
            let items = Arc::new(items);
            core.drawing.update(w, |m| m.items = Drawn(items));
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
